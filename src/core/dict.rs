use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Serialize;

// ---------- 默认常量（全项目单一真相源） ----------

pub const DEFAULT_SCRAPE_LANGUAGE: &str = "zh-CN";
pub const DEFAULT_MEDIA_LANGUAGE: &str = "zh";
pub const DEFAULT_SUBTITLE_SEARCH_LANGUAGE: &str = "zh-CN";
pub const DEFAULT_COUNTRY: &str = "CN";
pub const DEFAULT_AGENT: &str = "auto";
pub const DEFAULT_RATINGS_SOURCE: &str = "auto";
pub const DEFAULT_SHOW_ORDERING: &str = "tmdbAiring";
pub const DEFAULT_SUBTITLE_MODE: u8 = 1;
pub const DEFAULT_WEB_DENSITY: &str = "normal";
pub const DEFAULT_WEB_SUB_SIZE: &str = "medium";

// 媒体库类型常量
pub const LIB_TYPE_MOVIES: &str = "movies";
pub const LIB_TYPE_TVSHOWS: &str = "tvshows";
pub const LIB_TYPE_OTHER: &str = "other";

// 元数据代理常量
pub const AGENT_PLEX_MOVIE: &str = "tv.plex.agents.movie";
pub const AGENT_PLEX_SERIES: &str = "tv.plex.agents.series";
pub const AGENT_LOCAL_MEDIA: &str = "tv.plex.agents.localmedia";
pub const AGENT_NONE: &str = "tv.plex.agents.none";
pub const AGENT_TMDB: &str = "tmdb";
pub const AGENT_PUBLIC: &str = "public";

// Webhook 事件常量
pub const WEBHOOK_EVENT_PLAY: &str = "media.play";
pub const WEBHOOK_EVENT_PAUSE: &str = "media.pause";
pub const WEBHOOK_EVENT_RESUME: &str = "media.resume";
pub const WEBHOOK_EVENT_STOP: &str = "media.stop";
pub const WEBHOOK_EVENT_SCROBBLE: &str = "media.scrobble";
pub const WEBHOOK_EVENT_LIBRARY_NEW: &str = "library.new";

// ---------- 字典序列化结构 ----------

#[derive(Debug, Clone, Serialize)]
pub struct DictOption {
    pub value: &'static str,
    pub label: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_label: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<&'static [&'static str]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<u8>,
}

impl DictOption {
    const fn basic(value: &'static str, label: &'static str) -> Self {
        Self {
            value,
            label,
            short_label: None,
            badge: None,
            icon: None,
            extra: None,
            scopes: None,
            rank: None,
        }
    }

    const fn with_short(value: &'static str, label: &'static str, short_label: &'static str) -> Self {
        Self {
            value,
            label,
            short_label: Some(short_label),
            badge: None,
            icon: None,
            extra: None,
            scopes: None,
            rank: None,
        }
    }

    const fn with_badge(value: &'static str, label: &'static str, badge: &'static str) -> Self {
        Self {
            value,
            label,
            short_label: None,
            badge: Some(badge),
            icon: None,
            extra: None,
            scopes: None,
            rank: None,
        }
    }

    const fn with_extra(value: &'static str, label: &'static str, extra: &'static str) -> Self {
        Self {
            value,
            label,
            short_label: None,
            badge: None,
            icon: None,
            extra: Some(extra),
            scopes: None,
            rank: None,
        }
    }

    const fn with_rank(value: &'static str, label: &'static str, rank: u8) -> Self {
        Self {
            value,
            label,
            short_label: None,
            badge: None,
            icon: None,
            extra: None,
            scopes: None,
            rank: Some(rank),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LanguageInfo {
    pub code: &'static str,
    pub iso639_2: &'static str,
    pub main: &'static str,
    pub detail: &'static str,
    pub native: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct DictionaryDefaults {
    pub scrape_language: &'static str,
    pub media_language: &'static str,
    pub subtitle_search_language: &'static str,
    pub country: &'static str,
    pub agent: &'static str,
    pub ratings_source: &'static str,
    pub show_ordering: &'static str,
    pub subtitle_mode: u8,
    pub web_density: &'static str,
    pub web_sub_size: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct DictionaryCatalog {
    pub defaults: DictionaryDefaults,
    pub scrape_languages: Vec<DictOption>,
    pub media_languages: Vec<DictOption>,
    pub subtitle_search_languages: Vec<DictOption>,
    pub countries: Vec<DictOption>,
    pub library_types: Vec<DictOption>,
    pub metadata_agents: Vec<DictOption>,
    pub rematch_agents: Vec<DictOption>,
    pub rematch_media_types: Vec<DictOption>,
    pub ratings_sources: Vec<DictOption>,
    pub show_orderings: Vec<DictOption>,
    pub tri_state_bool: Vec<DictOption>,
    pub subtitle_modes: Vec<DictOption>,
    pub episode_sortings: Vec<DictOption>,
    pub season_displays: Vec<DictOption>,
    pub media_item_types: Vec<DictOption>,
    pub media_browse_types: Vec<DictOption>,
    pub media_browse_filters: Vec<DictOption>,
    pub media_browse_sorts: Vec<DictOption>,
    pub person_types: Vec<DictOption>,
    pub stream_types: Vec<DictOption>,
    pub probe_statuses: Vec<DictOption>,
    pub webhook_events: Vec<DictOption>,
    pub log_levels: Vec<DictOption>,
    pub alert_levels: Vec<DictOption>,
    pub job_statuses: Vec<DictOption>,
    pub protocols: Vec<DictOption>,
    pub playback_states: Vec<DictOption>,
    pub web_densities: Vec<DictOption>,
    pub web_sub_sizes: Vec<DictOption>,
    pub languages: Vec<LanguageInfo>,
    pub language_aliases: HashMap<&'static str, &'static str>,
}

const SCOPES_MOVIES: &[&str] = &[LIB_TYPE_MOVIES];
const SCOPES_TVSHOWS: &[&str] = &[LIB_TYPE_TVSHOWS];
const SCOPES_VIDEO_ONLINE: &[&str] = &[LIB_TYPE_MOVIES, LIB_TYPE_TVSHOWS];
const SCOPES_ALL_LIBS: &[&str] = &[LIB_TYPE_MOVIES, LIB_TYPE_TVSHOWS, LIB_TYPE_OTHER];

const PLEX_SYSTEM_AGENTS: &[(&str, &str, &str)] = &[
    (AGENT_PLEX_MOVIE, "Plex Movie", "movie"),
    (AGENT_PLEX_SERIES, "Plex Series", "show"),
    (AGENT_LOCAL_MEDIA, "Plex Local Media", "movie,show"),
    (AGENT_NONE, "Plex Personal Media", "movie,show"),
];

pub fn plex_system_agents() -> &'static [(&'static str, &'static str, &'static str)] {
    PLEX_SYSTEM_AGENTS
}

fn build_language_aliases() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("zh", "zh"),
        ("chi", "zh"),
        ("zho", "zh"),
        ("zh-cn", "zh-CN"),
        ("zh-hans", "zh-CN"),
        ("zh-sg", "zh-CN"),
        ("chs", "zh-CN"),
        ("sc", "zh-CN"),
        ("zh-tw", "zh-TW"),
        ("zh-hant", "zh-TW"),
        ("cht", "zh-TW"),
        ("tc", "zh-TW"),
        ("zh-hk", "zh-HK"),
        ("en", "en"),
        ("eng", "en"),
        ("en-us", "en-US"),
        ("en-gb", "en-GB"),
        ("ja", "ja"),
        ("jp", "ja"),
        ("jpn", "ja"),
        ("ja-jp", "ja-JP"),
        ("ko", "ko"),
        ("kr", "ko"),
        ("kor", "ko"),
        ("ko-kr", "ko-KR"),
        ("fr", "fr"),
        ("fra", "fr"),
        ("fre", "fr"),
        ("fr-fr", "fr-FR"),
        ("de", "de"),
        ("deu", "de"),
        ("ger", "de"),
        ("de-de", "de-DE"),
        ("es", "es"),
        ("spa", "es"),
        ("es-es", "es-ES"),
        ("ru", "ru"),
        ("rus", "ru"),
        ("ru-ru", "ru-RU"),
        ("it", "it"),
        ("ita", "it"),
        ("it-it", "it-IT"),
        ("pt", "pt"),
        ("por", "pt"),
        ("pt-br", "pt-BR"),
        ("th", "th"),
        ("tha", "th"),
        ("th-th", "th-TH"),
        ("vi", "vi"),
        ("vie", "vi"),
        ("vi-vn", "vi-VN"),
    ])
}

fn build_catalog() -> DictionaryCatalog {
    DictionaryCatalog {
        defaults: DictionaryDefaults {
            scrape_language: DEFAULT_SCRAPE_LANGUAGE,
            media_language: DEFAULT_MEDIA_LANGUAGE,
            subtitle_search_language: DEFAULT_SUBTITLE_SEARCH_LANGUAGE,
            country: DEFAULT_COUNTRY,
            agent: DEFAULT_AGENT,
            ratings_source: DEFAULT_RATINGS_SOURCE,
            show_ordering: DEFAULT_SHOW_ORDERING,
            subtitle_mode: DEFAULT_SUBTITLE_MODE,
            web_density: DEFAULT_WEB_DENSITY,
            web_sub_size: DEFAULT_WEB_SUB_SIZE,
        },
        scrape_languages: vec![
            DictOption::with_short("zh-CN", "简体中文 (zh-CN)", "简体中文"),
            DictOption::with_short("zh-TW", "繁体中文 (zh-TW)", "繁体中文"),
            DictOption::with_short("zh-HK", "香港繁体 (zh-HK)", "香港繁体"),
            DictOption::with_short("en-US", "英语（美国） (en-US)", "英语(美)"),
            DictOption::with_short("en-GB", "英语（英国） (en-GB)", "英语(英)"),
            DictOption::with_short("ja-JP", "日语 (ja-JP)", "日语"),
            DictOption::with_short("ko-KR", "韩语 (ko-KR)", "韩语"),
            DictOption::with_short("fr-FR", "法语 (fr-FR)", "法语"),
            DictOption::with_short("de-DE", "德语 (de-DE)", "德语"),
            DictOption::with_short("es-ES", "西班牙语 (es-ES)", "西班牙语"),
            DictOption::with_short("ru-RU", "俄语 (ru-RU)", "俄语"),
            DictOption::with_short("it-IT", "意大利语 (it-IT)", "意大利语"),
            DictOption::with_short("pt-BR", "葡萄牙语（巴西） (pt-BR)", "葡萄牙语"),
            DictOption::with_short("th-TH", "泰语 (th-TH)", "泰语"),
            DictOption::with_short("vi-VN", "越南语 (vi-VN)", "越南语"),
        ],
        media_languages: vec![
            DictOption::with_short("zh", "中文（通用） (zh)", "中文"),
            DictOption::with_short("zh-CN", "简体中文 (zh-CN)", "简体中文"),
            DictOption::with_short("zh-TW", "繁体中文 (zh-TW)", "繁体中文"),
            DictOption::with_short("zh-HK", "香港繁体 / 粤语 (zh-HK)", "粤语/繁体"),
            DictOption::with_short("en", "英语 (en)", "英语"),
            DictOption::with_short("ja", "日语 (ja)", "日语"),
            DictOption::with_short("ko", "韩语 (ko)", "韩语"),
            DictOption::with_short("fr", "法语 (fr)", "法语"),
            DictOption::with_short("de", "德语 (de)", "德语"),
            DictOption::with_short("es", "西班牙语 (es)", "西班牙语"),
            DictOption::with_short("ru", "俄语 (ru)", "俄语"),
            DictOption::with_short("it", "意大利语 (it)", "意大利语"),
            DictOption::with_short("pt", "葡萄牙语 (pt)", "葡萄牙语"),
            DictOption::with_short("th", "泰语 (th)", "泰语"),
            DictOption::with_short("vi", "越南语 (vi)", "越南语"),
        ],
        subtitle_search_languages: vec![
            DictOption::basic("zh-CN", "简体中文"),
            DictOption::basic("zh-TW", "繁体中文"),
            DictOption::basic("en", "英语"),
            DictOption::basic("ja", "日语"),
            DictOption::basic("ko", "韩语"),
            DictOption::basic("fr", "法语"),
            DictOption::basic("de", "德语"),
            DictOption::basic("es", "西班牙语"),
            DictOption::basic("all", "全部语言"),
        ],
        countries: vec![
            DictOption::basic("CN", "中国大陆 (CN)"),
            DictOption::basic("HK", "中国香港 (HK)"),
            DictOption::basic("TW", "中国台湾 (TW)"),
            DictOption::basic("US", "美国 (US)"),
            DictOption::basic("GB", "英国 (GB)"),
            DictOption::basic("JP", "日本 (JP)"),
            DictOption::basic("KR", "韩国 (KR)"),
            DictOption::basic("SG", "新加坡 (SG)"),
            DictOption::basic("FR", "法国 (FR)"),
            DictOption::basic("DE", "德国 (DE)"),
            DictOption::basic("CA", "加拿大 (CA)"),
            DictOption::basic("AU", "澳大利亚 (AU)"),
        ],
        library_types: vec![
            DictOption {
                value: LIB_TYPE_MOVIES,
                label: "电影 (Movies)",
                short_label: Some("电影"),
                badge: None,
                icon: Some("movie"),
                extra: Some(AGENT_PLEX_MOVIE),
                scopes: None,
                rank: None,
            },
            DictOption {
                value: LIB_TYPE_TVSHOWS,
                label: "剧集 (TV Shows)",
                short_label: Some("剧集"),
                badge: None,
                icon: Some("tv"),
                extra: Some(AGENT_PLEX_SERIES),
                scopes: None,
                rank: None,
            },
            DictOption {
                value: LIB_TYPE_OTHER,
                label: "其他视频 (Other Videos)",
                short_label: Some("其他视频"),
                badge: None,
                icon: Some("video"),
                extra: Some(AGENT_NONE),
                scopes: None,
                rank: None,
            },
        ],
        metadata_agents: vec![
            DictOption {
                value: AGENT_PLEX_MOVIE,
                label: "Plex Movie (默认)",
                short_label: Some("Plex Movie"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_MOVIES),
                rank: None,
            },
            DictOption {
                value: AGENT_PLEX_SERIES,
                label: "Plex Series (默认)",
                short_label: Some("Plex Series"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_TVSHOWS),
                rank: None,
            },
            DictOption {
                value: AGENT_TMDB,
                label: "TMDB v3",
                short_label: Some("TMDB"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_VIDEO_ONLINE),
                rank: None,
            },
            DictOption {
                value: AGENT_PUBLIC,
                label: "公开源",
                short_label: Some("公开源"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_VIDEO_ONLINE),
                rank: None,
            },
            DictOption {
                value: AGENT_LOCAL_MEDIA,
                label: "仅本地资源 (Local Media)",
                short_label: Some("本地媒体"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_ALL_LIBS),
                rank: None,
            },
            DictOption {
                value: AGENT_NONE,
                label: "仅文件名 (Personal Media)",
                short_label: Some("个人媒体"),
                badge: None,
                icon: None,
                extra: None,
                scopes: Some(SCOPES_ALL_LIBS),
                rank: None,
            },
        ],
        rematch_agents: vec![
            DictOption::basic("auto", "自动"),
            DictOption::basic("plex", "Plex"),
            DictOption::basic("tmdb", "TMDB"),
            DictOption::basic("public", "公开源"),
        ],
        rematch_media_types: vec![
            DictOption::basic("movie", "电影"),
            DictOption::basic("tv", "剧集"),
        ],
        ratings_sources: vec![
            DictOption::basic("auto", "自动 (auto)"),
            DictOption::basic("imdb", "IMDb"),
            DictOption::with_short("rottentomatoes", "烂番茄 (Rotten Tomatoes)", "烂番茄"),
            DictOption::basic("tmdb", "TMDB"),
        ],
        show_orderings: vec![
            DictOption::basic("tmdbAiring", "TMDB 播出顺序"),
            DictOption::basic("tmdbAbsolute", "TMDB 绝对集号"),
            DictOption::basic("tmdbDvd", "TMDB DVD / 分组顺序"),
            DictOption::basic("tvdbAiring", "TVDB 播出顺序"),
            DictOption::basic("tvdbDvd", "TVDB DVD 顺序"),
            DictOption::basic("tvdbAbsolute", "TVDB 绝对集号"),
        ],
        tri_state_bool: vec![
            DictOption::basic("true", "开启"),
            DictOption::basic("false", "关闭"),
        ],
        subtitle_modes: vec![
            DictOption::with_short("0", "手动选择 (Manual)", "手动"),
            DictOption::with_short("1", "外语音频时显示 (Foreign Audio)", "外语音频时自动显示"),
            DictOption::with_short("2", "始终开启 (Always On)", "始终显示"),
        ],
        episode_sortings: vec![
            DictOption::basic("oldest", "最旧优先（正序 E01→E10）"),
            DictOption::basic("newest", "最新优先（倒序 E10→E01）"),
        ],
        season_displays: vec![
            DictOption::basic("default", "显示季海报"),
            DictOption::basic("flat", "默认展开单集列表"),
        ],
        media_item_types: vec![
            DictOption::basic("Movie", "电影"),
            DictOption::basic("Series", "剧集"),
            DictOption::basic("Season", "季"),
            DictOption::basic("Episode", "单集"),
        ],
        media_browse_types: vec![
            DictOption::basic("Movie,Series", "全部条目"),
            DictOption::basic("Movie", "仅电影/视频"),
            DictOption::basic("Series", "仅剧集"),
        ],
        media_browse_filters: vec![
            DictOption::basic("", "全部状态"),
            DictOption::basic("unplayed", "未看"),
            DictOption::basic("played", "已看"),
            DictOption::basic("favorite", "收藏"),
        ],
        media_browse_sorts: vec![
            DictOption::basic("DateCreated:desc", "最近添加"),
            DictOption::basic("SortName:asc", "标题 A-Z"),
            DictOption::basic("ProductionYear:desc", "年份倒序"),
            DictOption::basic("CommunityRating:desc", "评分倒序"),
        ],
        person_types: vec![
            DictOption::basic("Director", "导演"),
            DictOption::basic("Writer", "编剧"),
            DictOption::basic("Producer", "制片"),
            DictOption::basic("Actor", "演员"),
        ],
        stream_types: vec![
            DictOption::basic("Video", "视频"),
            DictOption::basic("Audio", "音频"),
            DictOption::basic("Subtitle", "内封字幕"),
        ],
        probe_statuses: vec![
            DictOption::with_badge("probed", "ffprobe 精确", "ok"),
            DictOption::basic("lightweight", "轻量解析"),
            DictOption::basic("pending", "待探测"),
            DictOption::with_badge("failed", "探测失败", "err"),
        ],
        webhook_events: vec![
            DictOption::basic(WEBHOOK_EVENT_PLAY, "开始播放"),
            DictOption::basic(WEBHOOK_EVENT_PAUSE, "暂停播放"),
            DictOption::basic(WEBHOOK_EVENT_RESUME, "恢复播放"),
            DictOption::basic(WEBHOOK_EVENT_STOP, "停止播放"),
            DictOption::basic(WEBHOOK_EVENT_SCROBBLE, "自动已看"),
            DictOption::basic(WEBHOOK_EVENT_LIBRARY_NEW, "媒体库更新"),
        ],
        log_levels: vec![
            DictOption::with_rank("TRACE", "全部 (TRACE+)", 0),
            DictOption::with_rank("DEBUG", "DEBUG+", 1),
            DictOption::with_rank("INFO", "INFO+", 2),
            DictOption::with_rank("WARN", "WARN+", 3),
            DictOption::with_rank("ERROR", "ERROR", 4),
        ],
        alert_levels: vec![
            DictOption::basic("all", "全部级别"),
            DictOption::with_badge("error", "错误 (Error)", "err"),
            DictOption::with_badge("warn", "警告 (Warn)", "warn"),
            DictOption::with_badge("info", "信息 (Info)", "info"),
        ],
        job_statuses: vec![
            DictOption::with_badge("running", "运行中", "accent"),
            DictOption::with_badge("paused", "已暂停", "info"),
            DictOption::with_badge("completed", "已完成", "ok"),
            DictOption::with_badge("stopped", "已停止", ""),
            DictOption::with_badge("failed", "失败", "err"),
        ],
        protocols: vec![
            DictOption::with_badge("plex", "Plex", "accent"),
            DictOption::with_badge("jellyfin", "Jellyfin", "info"),
            DictOption::with_badge("emby", "Emby", "info"),
            DictOption::with_badge("web", "Web", "info"),
            DictOption::with_badge("direct", "Direct", "info"),
        ],
        playback_states: vec![
            DictOption::basic("playing", "播放中"),
            DictOption::basic("paused", "已暂停"),
            DictOption::basic("stopped", "已停止"),
            DictOption::basic("buffering", "缓冲中"),
        ],
        web_densities: vec![
            DictOption::basic("compact", "紧凑"),
            DictOption::basic("normal", "标准"),
            DictOption::basic("large", "宽松大图"),
        ],
        web_sub_sizes: vec![
            DictOption::with_extra("small", "小 (16px)", "16px"),
            DictOption::with_extra("medium", "中 (20px)", "20px"),
            DictOption::with_extra("large", "大 (26px)", "26px"),
        ],
        languages: vec![
            LanguageInfo {
                code: "zh",
                iso639_2: "zho",
                main: "中文",
                detail: "中文",
                native: "中文",
            },
            LanguageInfo {
                code: "zh-CN",
                iso639_2: "zho",
                main: "中文",
                detail: "中文（简体）",
                native: "简体中文",
            },
            LanguageInfo {
                code: "zh-TW",
                iso639_2: "zho",
                main: "中文",
                detail: "中文（繁体）",
                native: "繁體中文",
            },
            LanguageInfo {
                code: "zh-HK",
                iso639_2: "zho",
                main: "中文",
                detail: "中文（香港繁体）",
                native: "香港繁體",
            },
            LanguageInfo {
                code: "en",
                iso639_2: "eng",
                main: "英语",
                detail: "English",
                native: "English",
            },
            LanguageInfo {
                code: "en-US",
                iso639_2: "eng",
                main: "英语",
                detail: "英语（美国）",
                native: "English (US)",
            },
            LanguageInfo {
                code: "en-GB",
                iso639_2: "eng",
                main: "英语",
                detail: "英语（英国）",
                native: "English (UK)",
            },
            LanguageInfo {
                code: "ja",
                iso639_2: "jpn",
                main: "日语",
                detail: "日本語",
                native: "日本語",
            },
            LanguageInfo {
                code: "ja-JP",
                iso639_2: "jpn",
                main: "日语",
                detail: "日本語",
                native: "日本語",
            },
            LanguageInfo {
                code: "ko",
                iso639_2: "kor",
                main: "韩语",
                detail: "한국어",
                native: "한국어",
            },
            LanguageInfo {
                code: "ko-KR",
                iso639_2: "kor",
                main: "韩语",
                detail: "한국어",
                native: "한국어",
            },
            LanguageInfo {
                code: "fr",
                iso639_2: "fra",
                main: "法语",
                detail: "法语 (Français)",
                native: "Français",
            },
            LanguageInfo {
                code: "fr-FR",
                iso639_2: "fra",
                main: "法语",
                detail: "法语 (Français)",
                native: "Français",
            },
            LanguageInfo {
                code: "de",
                iso639_2: "deu",
                main: "德语",
                detail: "德语 (Deutsch)",
                native: "Deutsch",
            },
            LanguageInfo {
                code: "de-DE",
                iso639_2: "deu",
                main: "德语",
                detail: "德语 (Deutsch)",
                native: "Deutsch",
            },
            LanguageInfo {
                code: "es",
                iso639_2: "spa",
                main: "西班牙语",
                detail: "西班牙语 (Español)",
                native: "Español",
            },
            LanguageInfo {
                code: "es-ES",
                iso639_2: "spa",
                main: "西班牙语",
                detail: "西班牙语 (Español)",
                native: "Español",
            },
            LanguageInfo {
                code: "ru",
                iso639_2: "rus",
                main: "俄语",
                detail: "俄语 (Русский)",
                native: "Русский",
            },
            LanguageInfo {
                code: "ru-RU",
                iso639_2: "rus",
                main: "俄语",
                detail: "俄语 (Русский)",
                native: "Русский",
            },
            LanguageInfo {
                code: "it",
                iso639_2: "ita",
                main: "意大利语",
                detail: "意大利语 (Italiano)",
                native: "Italiano",
            },
            LanguageInfo {
                code: "it-IT",
                iso639_2: "ita",
                main: "意大利语",
                detail: "意大利语 (Italiano)",
                native: "Italiano",
            },
            LanguageInfo {
                code: "pt",
                iso639_2: "por",
                main: "葡萄牙语",
                detail: "葡萄牙语 (Português)",
                native: "Português",
            },
            LanguageInfo {
                code: "pt-BR",
                iso639_2: "por",
                main: "葡萄牙语",
                detail: "葡萄牙语（巴西）",
                native: "Português (BR)",
            },
            LanguageInfo {
                code: "th",
                iso639_2: "tha",
                main: "泰语",
                detail: "泰语 (ไทย)",
                native: "ไทย",
            },
            LanguageInfo {
                code: "th-TH",
                iso639_2: "tha",
                main: "泰语",
                detail: "泰语 (ไทย)",
                native: "ไทย",
            },
            LanguageInfo {
                code: "vi",
                iso639_2: "vie",
                main: "越南语",
                detail: "越南语 (Tiếng Việt)",
                native: "Tiếng Việt",
            },
            LanguageInfo {
                code: "vi-VN",
                iso639_2: "vie",
                main: "越南语",
                detail: "越南语 (Tiếng Việt)",
                native: "Tiếng Việt",
            },
        ],
        language_aliases: build_language_aliases(),
    }
}

pub fn catalog() -> &'static DictionaryCatalog {
    static CATALOG: OnceLock<DictionaryCatalog> = OnceLock::new();
    CATALOG.get_or_init(build_catalog)
}

// ---------- 归一化与查表辅助函数 ----------

/// 归一化在线字幕搜索/存储语言代码（兼容既有 subtitles::normalize_lang_code 语义并扩展语种）。
pub fn normalize_subtitle_lang(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase().replace('_', "-");
    if s.is_empty() {
        return DEFAULT_SUBTITLE_SEARCH_LANGUAGE.to_string();
    }
    match s.as_str() {
        "zh" | "chs" | "sc" | "chi" | "zho" | "zh-cn" | "zh-hans" | "zh-sg" => "zh-CN".to_string(),
        "cht" | "tc" | "zh-tw" | "zh-hk" | "zh-hant" => "zh-TW".to_string(),
        "en" | "eng" | "en-us" | "en-gb" => "en".to_string(),
        "ja" | "jp" | "jpn" | "ja-jp" => "ja".to_string(),
        "ko" | "kr" | "kor" | "ko-kr" => "ko".to_string(),
        "fr" | "fra" | "fre" | "fr-fr" => "fr".to_string(),
        "de" | "deu" | "ger" | "de-de" => "de".to_string(),
        "es" | "spa" | "es-es" => "es".to_string(),
        "ru" | "rus" | "ru-ru" => "ru".to_string(),
        "it" | "ita" | "it-it" => "it".to_string(),
        "pt" | "por" | "pt-br" => "pt".to_string(),
        "th" | "tha" | "th-th" => "th".to_string(),
        "vi" | "vie" | "vi-vn" => "vi".to_string(),
        "all" | "*" => "all".to_string(),
        _ => raw.trim().to_string(),
    }
}

pub fn lang_display_label(code: &str) -> &'static str {
    match normalize_subtitle_lang(code).as_str() {
        "zh-CN" => "中文（简体）",
        "zh-TW" => "中文（繁体）",
        "en" => "英语",
        "ja" => "日语",
        "ko" => "韩语",
        "fr" => "法语",
        "de" => "德语",
        "es" => "西班牙语",
        "ru" => "俄语",
        "it" => "意大利语",
        "pt" => "葡萄牙语",
        "th" => "泰语",
        "vi" => "越南语",
        "all" => "全部语言",
        _ => "其他语言",
    }
}

/// 从外挂字幕文件名后缀识别 ISO 639-2 语言代码与显示标题（供 parser::parse_subtitle_tags 调用）。
pub fn detect_subtitle_lang_iso639_2(
    suffix_lower: &str,
    tokens: &[&str],
) -> (Option<String>, &'static str) {
    if suffix_lower.contains("cht")
        || suffix_lower.contains("zh-tw")
        || suffix_lower.contains("zh-hk")
        || tokens.contains(&"tc")
        || suffix_lower.contains("繁体")
    {
        (Some("zho".to_string()), "繁体中文")
    } else if suffix_lower.contains("chs")
        || suffix_lower.contains("zh-cn")
        || suffix_lower.contains("zh")
        || suffix_lower.contains("chi")
        || tokens.contains(&"sc")
        || suffix_lower.contains("简体")
    {
        (Some("zho".to_string()), "简体中文")
    } else if suffix_lower.contains("eng") || tokens.contains(&"en") {
        (Some("eng".to_string()), "English")
    } else if suffix_lower.contains("jpn") || tokens.contains(&"ja") || tokens.contains(&"jp") {
        (Some("jpn".to_string()), "日本語")
    } else if suffix_lower.contains("kor") || tokens.contains(&"ko") || tokens.contains(&"kr") {
        (Some("kor".to_string()), "한국어")
    } else if suffix_lower.contains("fra") || suffix_lower.contains("fre") || tokens.contains(&"fr") {
        (Some("fra".to_string()), "Français")
    } else if suffix_lower.contains("deu") || suffix_lower.contains("ger") || tokens.contains(&"de") {
        (Some("deu".to_string()), "Deutsch")
    } else if suffix_lower.contains("spa") || tokens.contains(&"es") {
        (Some("spa".to_string()), "Español")
    } else {
        (None, "")
    }
}

/// 归一化刮削语言（BCP-47）。空值返回空串；已知别名映射到标准 BCP-47；未知自定义值原样保留。
pub fn normalize_scrape_language(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let key = trimmed.to_ascii_lowercase().replace('_', "-");
    match key.as_str() {
        "zh" | "chi" | "zho" | "chs" | "sc" | "zh-cn" | "zh-hans" | "zh-sg" => "zh-CN".to_string(),
        "cht" | "tc" | "zh-tw" | "zh-hant" => "zh-TW".to_string(),
        "zh-hk" => "zh-HK".to_string(),
        "en" | "eng" | "en-us" => "en-US".to_string(),
        "en-gb" => "en-GB".to_string(),
        "ja" | "jp" | "jpn" | "ja-jp" => "ja-JP".to_string(),
        "ko" | "kr" | "kor" | "ko-kr" => "ko-KR".to_string(),
        "fr" | "fra" | "fre" | "fr-fr" => "fr-FR".to_string(),
        "de" | "deu" | "ger" | "de-de" => "de-DE".to_string(),
        "es" | "spa" | "es-es" => "es-ES".to_string(),
        "ru" | "rus" | "ru-ru" => "ru-RU".to_string(),
        "it" | "ita" | "it-it" => "it-IT".to_string(),
        "pt" | "por" | "pt-br" => "pt-BR".to_string(),
        "th" | "tha" | "th-th" => "th-TH".to_string(),
        "vi" | "vie" | "vi-vn" => "vi-VN".to_string(),
        _ => trimmed.to_string(),
    }
}

/// 归一化音轨/字幕偏好语言。保留 `"zh"` 不强转为 `"zh-CN"`，兼容既有默认值与断言；未知自定义值原样保留。
pub fn normalize_media_language(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let key = trimmed.to_ascii_lowercase().replace('_', "-");
    if let Some(&canonical) = catalog().language_aliases.get(key.as_str()) {
        canonical.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 归一化国家/地区代码（大写 ISO 3166-1 alpha-2）。空值返回空串。
pub fn normalize_country_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

/// 归一化评分来源标识。空值返回空串。
pub fn normalize_ratings_source(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" => String::new(),
        "rt" | "rottentomatoes" => "rottentomatoes".to_string(),
        "themoviedb" | "tmdb" => "tmdb".to_string(),
        "imdb" => "imdb".to_string(),
        "auto" => "auto".to_string(),
        _ => lower,
    }
}

/// 归一化剧集排序标识。空值返回空串。
pub fn normalize_show_ordering(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "" => String::new(),
        "tmdbairing" => "tmdbAiring".to_string(),
        "tmdbabsolute" => "tmdbAbsolute".to_string(),
        "tmdbdvd" => "tmdbDvd".to_string(),
        "tvdbairing" => "tvdbAiring".to_string(),
        "tvdbdvd" => "tvdbDvd".to_string(),
        "tvdbabsolute" => "tvdbAbsolute".to_string(),
        _ => trimmed.to_string(),
    }
}

/// 归一化媒体库类型。
pub fn normalize_collection_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tvshows" | "show" | "tv" => LIB_TYPE_TVSHOWS,
        "other" | "homevideos" => LIB_TYPE_OTHER,
        _ => LIB_TYPE_MOVIES,
    }
}

/// 按媒体库类型返回默认代理配置值。
pub fn default_agent_for_library_type(collection_type: &str) -> &'static str {
    if normalize_collection_type(collection_type) == LIB_TYPE_OTHER {
        AGENT_NONE
    } else {
        DEFAULT_AGENT
    }
}

/// 将媒体库 `agent`（含 `auto`/空）解析为对外 Plex `section` 展示的规范代理标识。
pub fn resolved_plex_agent(agent: &str, collection_type: &str) -> &'static str {
    let a = agent.trim().to_ascii_lowercase();
    match a.as_str() {
        AGENT_PLEX_MOVIE => AGENT_PLEX_MOVIE,
        AGENT_PLEX_SERIES => AGENT_PLEX_SERIES,
        AGENT_LOCAL_MEDIA => AGENT_LOCAL_MEDIA,
        AGENT_NONE => AGENT_NONE,
        AGENT_TMDB => AGENT_TMDB,
        AGENT_PUBLIC => AGENT_PUBLIC,
        _ => match normalize_collection_type(collection_type) {
            LIB_TYPE_TVSHOWS => AGENT_PLEX_SERIES,
            LIB_TYPE_OTHER => AGENT_NONE,
            _ => AGENT_PLEX_MOVIE,
        },
    }
}

pub fn plex_section_type(collection_type: &str) -> &'static str {
    if normalize_collection_type(collection_type) == LIB_TYPE_TVSHOWS {
        "show"
    } else {
        "movie"
    }
}

pub fn plex_item_type_and_tag(item_type: &str) -> (&'static str, &'static str) {
    match item_type {
        "Movie" => ("movie", "Video"),
        "Series" => ("show", "Directory"),
        "Season" => ("season", "Directory"),
        "Episode" => ("episode", "Video"),
        _ => ("movie", "Video"),
    }
}

pub fn normalize_jellyfin_item_type(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "video" => Some("Movie".to_string()),
        "series" => Some("Series".to_string()),
        "season" => Some("Season".to_string()),
        "episode" => Some("Episode".to_string()),
        "boxset" => Some("BoxSet".to_string()),
        "playlist" => Some("Playlist".to_string()),
        "" => None,
        _ => Some(raw.trim().to_string()),
    }
}

pub fn log_level_rank(level: &str) -> u8 {
    match level.trim().to_ascii_uppercase().as_str() {
        "ERROR" => 4,
        "WARN" => 3,
        "INFO" => 2,
        "DEBUG" => 1,
        "TRACE" => 0,
        _ => 0,
    }
}

pub fn webhook_event_for_playback_state(state: &str) -> Option<&'static str> {
    match state {
        "playing" => Some(WEBHOOK_EVENT_PLAY),
        "paused" => Some(WEBHOOK_EVENT_PAUSE),
        "resumed" | "resume" => Some(WEBHOOK_EVENT_RESUME),
        "stopped" => Some(WEBHOOK_EVENT_STOP),
        "scrobble" => Some(WEBHOOK_EVENT_SCROBBLE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn assert_unique_non_empty(name: &str, items: &[DictOption]) {
        assert!(!items.is_empty(), "{name} 不能为空");
        let mut seen = HashSet::new();
        for it in items {
            assert!(!it.label.trim().is_empty(), "{name} 存在空 label");
            assert!(
                seen.insert(it.value),
                "{name} 存在重复 value: {}",
                it.value
            );
        }
    }

    #[test]
    fn catalog_integrity_and_defaults() {
        let c = catalog();
        assert_unique_non_empty("scrape_languages", &c.scrape_languages);
        assert_unique_non_empty("media_languages", &c.media_languages);
        assert_unique_non_empty("subtitle_search_languages", &c.subtitle_search_languages);
        assert_unique_non_empty("countries", &c.countries);
        assert_unique_non_empty("library_types", &c.library_types);
        assert_unique_non_empty("metadata_agents", &c.metadata_agents);
        assert_unique_non_empty("rematch_agents", &c.rematch_agents);
        assert_unique_non_empty("rematch_media_types", &c.rematch_media_types);
        assert_unique_non_empty("ratings_sources", &c.ratings_sources);
        assert_unique_non_empty("show_orderings", &c.show_orderings);
        assert_unique_non_empty("tri_state_bool", &c.tri_state_bool);
        assert_unique_non_empty("subtitle_modes", &c.subtitle_modes);
        assert_unique_non_empty("episode_sortings", &c.episode_sortings);
        assert_unique_non_empty("season_displays", &c.season_displays);
        assert_unique_non_empty("media_item_types", &c.media_item_types);
        assert_unique_non_empty("media_browse_types", &c.media_browse_types);
        assert_unique_non_empty("media_browse_filters", &c.media_browse_filters);
        assert_unique_non_empty("media_browse_sorts", &c.media_browse_sorts);
        assert_unique_non_empty("person_types", &c.person_types);
        assert_unique_non_empty("stream_types", &c.stream_types);
        assert_unique_non_empty("probe_statuses", &c.probe_statuses);
        assert_unique_non_empty("webhook_events", &c.webhook_events);
        assert_unique_non_empty("log_levels", &c.log_levels);
        assert_unique_non_empty("alert_levels", &c.alert_levels);
        assert_unique_non_empty("job_statuses", &c.job_statuses);
        assert_unique_non_empty("protocols", &c.protocols);
        assert_unique_non_empty("playback_states", &c.playback_states);
        assert_unique_non_empty("web_densities", &c.web_densities);
        assert_unique_non_empty("web_sub_sizes", &c.web_sub_sizes);

        // 默认值均须存在于对应字典内
        assert!(c.scrape_languages.iter().any(|x| x.value == c.defaults.scrape_language));
        assert!(c.media_languages.iter().any(|x| x.value == c.defaults.media_language));
        assert!(c
            .subtitle_search_languages
            .iter()
            .any(|x| x.value == c.defaults.subtitle_search_language));
        assert!(c.countries.iter().any(|x| x.value == c.defaults.country));
        assert!(c.ratings_sources.iter().any(|x| x.value == c.defaults.ratings_source));
        assert!(c.show_orderings.iter().any(|x| x.value == c.defaults.show_ordering));
        assert!(c
            .subtitle_modes
            .iter()
            .any(|x| x.value == c.defaults.subtitle_mode.to_string()));
        assert!(c.web_densities.iter().any(|x| x.value == c.defaults.web_density));
        assert!(c.web_sub_sizes.iter().any(|x| x.value == c.defaults.web_sub_size));

        // 验证语言别名目标均存在于 languages 中
        let lang_codes: HashSet<&str> = c.languages.iter().map(|l| l.code).collect();
        for (alias, target) in &c.language_aliases {
            assert!(
                lang_codes.contains(target),
                "language_aliases[{alias}] 指向未知代码 {target}"
            );
        }
    }

    #[test]
    fn normalizers_work_as_expected() {
        assert_eq!(normalize_scrape_language("zh_cn"), "zh-CN");
        assert_eq!(normalize_scrape_language("chs"), "zh-CN");
        assert_eq!(normalize_scrape_language("en_us"), "en-US");
        assert_eq!(normalize_scrape_language("xx-YY"), "xx-YY");
        assert_eq!(normalize_scrape_language("  "), "");

        assert_eq!(normalize_media_language("zh"), "zh");
        assert_eq!(normalize_media_language("zho"), "zh");
        assert_eq!(normalize_media_language("zh_cn"), "zh-CN");
        assert_eq!(normalize_media_language("eng"), "en");
        assert_eq!(normalize_media_language("custom-lang"), "custom-lang");

        assert_eq!(normalize_subtitle_lang(""), "zh-CN");
        assert_eq!(normalize_subtitle_lang("cht"), "zh-TW");
        assert_eq!(normalize_subtitle_lang("eng"), "en");
        assert_eq!(normalize_subtitle_lang("*"), "all");
        assert_eq!(lang_display_label("zh-TW"), "中文（繁体）");
        assert_eq!(lang_display_label("ru"), "俄语");

        assert_eq!(detect_subtitle_lang_iso639_2("en.sdh", &["en", "sdh"]), (Some("eng".into()), "English"));
        assert_eq!(detect_subtitle_lang_iso639_2("chs.ass", &["chs", "ass"]), (Some("zho".into()), "简体中文"));
        assert_eq!(detect_subtitle_lang_iso639_2("cht", &["cht"]), (Some("zho".into()), "繁体中文"));

        assert_eq!(normalize_country_code(" cn "), "CN");
        assert_eq!(normalize_ratings_source("RT"), "rottentomatoes");
        assert_eq!(normalize_ratings_source("themoviedb"), "tmdb");
        assert_eq!(normalize_show_ordering("tvdbdvd"), "tvdbDvd");
        assert_eq!(normalize_show_ordering("TVDBABSOLUTE"), "tvdbAbsolute");

        assert_eq!(normalize_collection_type("homevideos"), LIB_TYPE_OTHER);
        assert_eq!(normalize_collection_type("show"), LIB_TYPE_TVSHOWS);
        assert_eq!(default_agent_for_library_type("other"), AGENT_NONE);
        assert_eq!(default_agent_for_library_type("movies"), DEFAULT_AGENT);
        assert_eq!(resolved_plex_agent("auto", "tvshows"), AGENT_PLEX_SERIES);
        assert_eq!(resolved_plex_agent("auto", "other"), AGENT_NONE);
        assert_eq!(resolved_plex_agent("auto", "movies"), AGENT_PLEX_MOVIE);
        assert_eq!(resolved_plex_agent("tmdb", "movies"), AGENT_TMDB);

        assert_eq!(log_level_rank("error"), 4);
        assert_eq!(log_level_rank("WARN"), 3);
        assert_eq!(log_level_rank("info"), 2);
        assert_eq!(log_level_rank("debug"), 1);
        assert_eq!(log_level_rank("trace"), 0);

        assert_eq!(webhook_event_for_playback_state("playing"), Some(WEBHOOK_EVENT_PLAY));
        assert_eq!(webhook_event_for_playback_state("scrobble"), Some(WEBHOOK_EVENT_SCROBBLE));
        assert_eq!(webhook_event_for_playback_state("other"), None);
    }
}
