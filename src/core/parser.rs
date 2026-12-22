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
    "telesync", "webrip", "web-dl", "wp", "workprint", "ac3", "eac3", "ddp", "dd5", "divx",
    "fragment", "limited", "ogg", "ogm", "ntsc", "pal", "ps3avchd", "720i", "720p", "1080i",
    "1080p", "2160p", "remux", "x264", "x265", "xvid", "vorbis", "aac", "dts", "dtshd", "dts-hd",
    "fs", "ws", "1920x1080", "1280x720", "3840x2160", "h264", "h265", "hevc", "av1", "prores",
    "uhd", "4k", "hdr", "hdr10", "hdr10+", "dovi", "dv", "truehd", "atmos", "flac", "10bit",
];

const GARBAGE_MISC: &[&str] = &[
    "multi", "multisubs", "cd1", "cd2", "1cd", "2cd", "custom", "internal", "repack", "read.nfo",
    "readnfo", "nfofix", "proper", "rerip", "dubbed", "subbed", "extended", "unrated", "xxx",
    "nfo", "dvxa", "web", "se", "dl", "avc", "h", "264", "265",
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
    // 过滤 < 300MB 的 Sample 样片（对齐 Plex VideoFiles.py）
    if re_sample_file().is_match(file_name) {
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() < 300 * 1024 * 1024 {
                return false;
            }
        }
    }
    // 过滤 0 字节坏文件（保留测试用的非空小文件）
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() == 0 {
            return false;
        }
    }
    true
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
            r"(?i)(?P<show>.*?)[s](?P<season>[0-9]{1,2})[._ ]*[e]p?(?P<ep>[0-9]{1,3})(?:[- ._]*[s]?[0-9]{0,2}[- ]?[e+]p?(?P<secondEp>[0-9]{1,3}))?",
        )
        .unwrap()
    })
}

fn re_s_dash_e() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?P<show>.*?)[s](?P<season>[0-9]{2})[-._ ]+(?P<ep>[0-9]{1,3})").unwrap())
}

fn re_x_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?P<show>.*?)(?:[^0-9]|^)(?P<season>19[3-9][0-9]|20[0-5][0-9]|[0-9]{1,2})x(?P<ep>[0-9]{1,3})(?:-(?:[0-9]+x)?(?P<secondEp>[0-9]{1,3}))?",
        )
        .unwrap()
    })
}

fn re_sp_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:.*?)(?:^|[-._ ])+sp(?P<ep>[0-9]{2,3})(?:[-._ ]|v[0-9]+|$)+").unwrap())
}

fn re_cn_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"第\s*(\d{1,3})\s*[集话話]").unwrap())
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
        Regex::new(r"(?i)(?:\b|_|\.)(?P<title>(?:NC|(?:Creditless|Clean)[ ._])?(?:OP|ED|Opening|Ending|OPED)(?:[ ._]?(?P<index>\d{1,2})[A-Za-z]?)?)(?:v\d)?(?:\b|_|\.)")
            .unwrap()
    })
}

fn re_ep_of() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?P<ep>[0-9]{1,4})[.\s_-]*of[.\s_-]*[0-9]{1,4}").unwrap())
}

fn re_ep_prefix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:\b|_)e[p]?[.\s_-]*(?P<ep>[0-9]{2,4})(?:[^0-9]|$)").unwrap())
}

fn re_leading_ep() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?P<ep>[0-9]{1,3})[\s._-]+").unwrap())
}

fn re_season_dir() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:season|s|第)\s*(\d{1,2})\s*(?:季)?").unwrap())
}

fn re_preclean_tech() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:[hx]\.?26[45]|(?:480|720|1080|2160)[pi]|[0-9]{3,4}x[0-9]{3,4})").unwrap()
    })
}

fn clean_title(raw: &str) -> String {
    let s = raw
        .replace('.', " ")
        .replace('_', " ")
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
        .split(|c: char| matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '+'))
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
        .split(|c: char| matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '+'))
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
    re_sxe().is_match(&pre) || re_s_dash_e().is_match(&pre) || re_x_ep().is_match(&pre)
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
    } else if lower.contains("ac3") || lower.contains("dd5") {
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

    let mut air_date: Option<String> = None;
    let mut end_episode: Option<i32> = None;

    let (season_number, episode_number, title_prefix, title_after) =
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
                clean_title(&pre[m.end()..]),
            )
        } else if let Some(cap) = re_s_dash_e().captures(&pre) {
            let m = cap.get(0).unwrap();
            (
                cap["season"].parse::<i32>().unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                clean_title(&pre[..m.start()]),
                clean_title(&pre[m.end()..]),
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
                clean_title(&pre[m.end()..]),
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
                clean_title(&clean_stem_raw[m.end()..]),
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
                clean_title(&clean_stem_raw[m.end()..]),
            )
        } else if let Some(cap) = re_sp_ep().captures(&pre) {
            (0, cap["ep"].parse::<i32>().unwrap_or(1), String::new(), String::new())
        } else if let Some(cap) = re_cn_ep().captures(&pre) {
            let m = cap.get(0).unwrap();
            (
                dir_season.unwrap_or(1),
                cap[1].parse::<i32>().unwrap_or(1),
                clean_title(&pre[..m.start()]),
                clean_title(&pre[m.end()..]),
            )
        } else if let Some(cap) = re_anime_oped().captures(&pre) {
            let idx = cap
                .name("index")
                .and_then(|x| x.as_str().parse::<i32>().ok())
                .unwrap_or(1);
            (0, idx, String::new(), cap["title"].to_string())
        } else if let Some(cap) = re_ep_of().captures(&pre) {
            (
                dir_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
            )
        } else if let Some(cap) = re_ep_prefix().captures(&pre) {
            (
                dir_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
            )
        } else if let Some(cap) = re_leading_ep().captures(&pre) {
            (
                dir_season.unwrap_or(1),
                cap["ep"].parse::<i32>().unwrap_or(1),
                String::new(),
                String::new(),
            )
        } else {
            (dir_season.unwrap_or(1), 1, String::new(), String::new())
        };

    let series_source = if components.len() >= 2 {
        clean_series_raw
    } else if !title_prefix.is_empty() {
        title_prefix
    } else {
        clean_stem_raw
    };

    let (series_title, series_year) = if let Some(cap) = re_movie_year_paren().captures(&series_source)
    {
        (clean_title(&cap[1]), cap[2].parse::<i32>().ok())
    } else {
        clean_video_name(&series_source)
    };

    let episode_title = if !title_after.is_empty() && title_after.len() < 80 {
        let cut = title_after
            .split(|c| c == '[' || c == '(')
            .next()
            .unwrap_or("")
            .trim();
        let lower = cut.to_ascii_lowercase();
        if !cut.is_empty()
            && !lower.contains("2160p")
            && !lower.contains("1080p")
            && !lower.contains("720p")
            && !lower.contains("web-dl")
            && !lower.contains("bluray")
            && !lower.contains("remux")
        {
            Some(cut.to_string())
        } else {
            None
        }
    } else {
        None
    };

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

fn parse_season_dir(name: &str) -> Option<i32> {
    let lower = name.to_ascii_lowercase();
    if lower == "specials" || lower.contains("ova") || lower.contains("特典") {
        return Some(0);
    }
    re_season_dir()
        .captures(name)
        .and_then(|c| c[1].parse::<i32>().ok())
}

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

/// 扫描与视频文件同目录下的外挂字幕文件
pub fn discover_external_subtitles(video_path: &Path, start_index: i32) -> Vec<ExternalSubtitleRecord> {
    let Some(dir) = video_path.parent() else {
        return Vec::new();
    };
    let Some(stem) = video_path.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_ascii_lowercase();
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut matched = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase())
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
            if rest.starts_with('.') || rest.starts_with('-') || rest.starts_with('_') {
                &rest[1..]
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

        let (language, title, is_forced, is_default) = parse_subtitle_tags(suffix, &ext);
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
    let tokens: Vec<&str> = lower.split(['.', '-', '_']).filter(|t| !t.is_empty()).collect();
    let is_forced = tokens.contains(&"forced");
    let is_sdh = tokens.contains(&"sdh") || tokens.contains(&"hi");
    let is_default = tokens.contains(&"default")
        || lower.contains("zh")
        || lower.contains("chs");

    let (lang, label) = if lower.contains("cht")
        || lower.contains("zh-tw")
        || lower.contains("zh-hk")
        || tokens.contains(&"tc")
        || lower.contains("繁体")
    {
        (Some("zho".to_string()), "繁体中文")
    } else if lower.contains("chs")
        || lower.contains("zh-cn")
        || lower.contains("zh")
        || lower.contains("chi")
        || tokens.contains(&"sc")
        || lower.contains("简体")
    {
        (Some("zho".to_string()), "简体中文")
    } else if lower.contains("eng") || tokens.contains(&"en") {
        (Some("eng".to_string()), "English")
    } else if lower.contains("jpn") || tokens.contains(&"ja") || tokens.contains(&"jp") {
        (Some("jpn".to_string()), "日本語")
    } else if lower.contains("kor") || tokens.contains(&"ko") || tokens.contains(&"kr") {
        (Some("kor".to_string()), "한국어")
    } else {
        (None, "")
    };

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
}
