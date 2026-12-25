use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub is_admin: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRecord {
    #[serde(default)]
    pub token_id: String,
    pub token_preview: String,
    pub user_id: String,
    #[serde(default)]
    pub username: Option<String>,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub client_name: Option<String>,
    pub protocol: String,
    pub last_used_at: String,
    pub created_at: String,
}

fn default_agent() -> String {
    crate::core::dict::DEFAULT_AGENT.to_string()
}

fn default_plex_metadata_url() -> String {
    "https://metadata.provider.plex.tv".to_string()
}

fn default_plex_country() -> String {
    crate::core::dict::DEFAULT_COUNTRY.to_string()
}

fn default_plex_ratings_source() -> String {
    crate::core::dict::DEFAULT_RATINGS_SOURCE.to_string()
}

fn default_plex_show_ordering() -> String {
    crate::core::dict::DEFAULT_SHOW_ORDERING.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryAgentPrefs {
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub show_ordering: String,
    #[serde(default)]
    pub ratings_source: String,
    #[serde(default)]
    pub use_original_title: Option<bool>,
    #[serde(default)]
    pub localized_artwork: Option<bool>,
    #[serde(default)]
    pub use_season_titles: Option<bool>,
    #[serde(default)]
    pub include_adult: Option<bool>,
    #[serde(default)]
    pub auto_collection_threshold: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryRecord {
    pub id: String,
    pub name: String,
    pub collection_type: String,
    pub paths: Vec<String>,
    pub prefer_nfo: bool,
    pub enable_watch: bool,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "default_true")]
    pub auto_collections: bool,
    #[serde(default)]
    pub hidden_from_home: bool,
    #[serde(default = "default_agent")]
    pub agent: String,
    #[serde(default)]
    pub agent_prefs: LibraryAgentPrefs,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonEntry {
    pub name: String,
    pub role: Option<String>,
    pub person_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImagePaths {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterEntry {
    pub index: i32,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItemRecord {
    pub id: String,
    pub library_id: String,
    pub parent_id: Option<String>,
    pub series_id: Option<String>,
    pub item_type: String,
    pub title: String,
    pub original_title: Option<String>,
    pub sort_title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub premiere_date: Option<String>,
    pub runtime_ticks: Option<i64>,
    pub rating: Option<f64>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub plex_guid: Option<String>,
    pub metadata_locked: bool,
    pub genres: Vec<String>,
    pub people: Vec<PersonEntry>,
    pub studios: Vec<String>,
    pub image_paths: ImagePaths,
    #[serde(default)]
    pub trashed_at: Option<String>,
    #[serde(default)]
    pub tagline: Option<String>,
    #[serde(default)]
    pub content_rating: Option<String>,
    #[serde(default)]
    pub locked_fields: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub item_prefs: serde_json::Value,
    pub date_added: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaFileRecord {
    pub id: String,
    pub item_id: String,
    pub path: String,
    pub size: i64,
    pub mtime_ms: i64,
    pub container: String,
    pub version_label: Option<String>,
    pub fingerprint: String,
    pub probe_status: String,
    pub duration_ms: Option<i64>,
    pub bitrate: Option<i64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub chapters_json: String,
    pub probed_at: Option<String>,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaStreamRecord {
    pub stream_index: i32,
    pub stream_type: String,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub bit_depth: Option<i32>,
    pub video_range: Option<String>,
    pub channels: Option<i32>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_external: bool,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub color_transfer: Option<String>,
    #[serde(default)]
    pub color_primaries: Option<String>,
    #[serde(default)]
    pub channel_layout: Option<String>,
    #[serde(default)]
    pub codec_long_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalSubtitleRecord {
    pub sub_index: i32,
    pub path: String,
    pub format: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_forced: bool,
    pub is_default: bool,
    pub size: i64,
    pub mtime_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct BatchLoadOpts {
    pub files_and_streams: bool,
    pub subtitles: bool,
    pub stream_prefs: bool,
    pub unwatched_tree_counts: bool,
    pub parent_series_titles: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MediaBatchContext {
    pub user_data: std::collections::HashMap<String, UserItemDataRecord>,
    pub files_by_item: std::collections::HashMap<String, Vec<MediaFileRecord>>,
    pub streams_by_file: std::collections::HashMap<String, Vec<MediaStreamRecord>>,
    pub subtitles_by_file: std::collections::HashMap<String, Vec<ExternalSubtitleRecord>>,
    pub stream_prefs_by_file: std::collections::HashMap<String, UserMediaStreamPref>,
    pub unwatched_by_tree: std::collections::HashMap<String, (i64, i64)>,
    pub titles_by_id: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserItemDataRecord {
    pub user_id: String,
    pub item_id: String,
    pub position_ticks: i64,
    pub played: bool,
    pub play_count: i32,
    pub is_favorite: bool,
    pub last_played_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionRecord {
    pub id: String,
    pub library_id: Option<String>,
    pub name: String,
    pub sort_name: String,
    pub overview: Option<String>,
    pub tmdb_collection_id: Option<String>,
    pub poster_path: Option<String>,
    pub is_manual: bool,
    pub item_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistRecord {
    pub id: String,
    pub owner_user_id: String,
    pub name: String,
    pub summary: Option<String>,
    pub playlist_type: String,
    pub is_public: bool,
    pub item_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistItemEntry {
    pub position: i32,
    pub item: MediaItemRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackHistoryRecord {
    pub id: i64,
    pub user_id: String,
    pub username: Option<String>,
    pub item_id: String,
    pub item_title: Option<String>,
    pub client_name: Option<String>,
    pub device_name: Option<String>,
    pub protocol: String,
    pub play_method: String,
    pub bytes_sent: i64,
    pub duration_watched_sec: i64,
    pub started_at: String,
    pub stopped_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlaybackStatsSummary {
    pub days: u32,
    pub total_plays: i64,
    pub total_bytes_sent: i64,
    pub total_duration_sec: i64,
    pub unique_users: i64,
    pub unique_items: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanJobRecord {
    pub id: i64,
    pub library_id: Option<String>,
    pub status: String,
    pub total_files: i64,
    pub processed_files: i64,
    pub matched_count: i64,
    pub failed_count: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaExtraRecord {
    pub id: String,
    pub item_id: String,
    pub library_id: String,
    pub extra_type: String,
    pub title: String,
    pub path: String,
    pub size: i64,
    pub mtime_ms: i64,
    pub container: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonSummary {
    pub id: String,
    pub name: String,
    pub person_type: String,
    pub thumb: Option<String>,
    pub item_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioSummary {
    pub id: String,
    pub name: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ItemQuery {
    pub library_id: Option<String>,
    /// `None` = 不限制（管理员），`Some(vec)` = 仅允许访问这些媒体库（空列表须短路返回空结果）
    pub allowed_library_ids: Option<Vec<String>>,
    pub parent_id: Option<String>,
    pub series_id: Option<String>,
    pub item_types: Vec<String>,
    pub ids: Vec<String>,
    pub search_term: Option<String>,
    pub person: Option<String>,
    pub person_ids: Vec<String>,
    pub genre: Option<String>,
    pub studio: Option<String>,
    pub recursive: bool,
    pub sort_by: Option<String>,
    pub sort_desc: bool,
    pub only_unplayed: bool,
    pub only_played: bool,
    pub only_favorite: bool,
    pub start_index: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryCounts {
    pub movies: i64,
    pub series: i64,
    pub episodes: i64,
    pub libraries: i64,
}

fn default_true() -> bool {
    true
}

fn default_log_max_files() -> u32 {
    5
}

fn default_watched_threshold() -> u8 {
    90
}

fn default_lan_networks() -> String {
    "192.168.0.0/16,10.0.0.0/8,172.16.0.0/12".to_string()
}

fn default_short_lang() -> String {
    crate::core::dict::DEFAULT_MEDIA_LANGUAGE.to_string()
}

fn default_subtitle_mode() -> u8 {
    crate::core::dict::DEFAULT_SUBTITLE_MODE
}

fn default_butler_start() -> u8 {
    2
}

fn default_butler_end() -> u8 {
    5
}

fn default_butler_backup_keep() -> u32 {
    4
}

fn default_min_collection_size() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    pub enabled: bool,
    pub last_status: Option<i32>,
    pub last_error: Option<String>,
    pub last_triggered_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRecord {
    pub id: i64,
    pub level: String,
    pub category: String,
    pub title: String,
    pub detail: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPreferencesRecord {
    pub user_id: String,
    #[serde(default = "default_short_lang")]
    pub preferred_audio_language: String,
    #[serde(default = "default_short_lang")]
    pub preferred_subtitle_language: String,
    #[serde(default = "default_subtitle_mode")]
    pub subtitle_mode: u8,
    #[serde(default = "default_true")]
    pub auto_select_audio: bool,
    #[serde(default)]
    pub web_prefs: serde_json::Value,
    #[serde(default)]
    pub updated_at: String,
}

impl UserPreferencesRecord {
    pub fn default_for(user_id: &str) -> Self {
        Self {
            user_id: user_id.to_string(),
            preferred_audio_language: default_short_lang(),
            preferred_subtitle_language: default_short_lang(),
            subtitle_mode: default_subtitle_mode(),
            auto_select_audio: true,
            web_prefs: serde_json::json!({}),
            updated_at: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserMediaStreamPref {
    pub user_id: String,
    pub file_id: String,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_key: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaEditPatch {
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub sort_title: Option<String>,
    pub year: Option<i32>,
    pub premiere_date: Option<String>,
    pub tagline: Option<String>,
    pub content_rating: Option<String>,
    pub rating: Option<f64>,
    pub overview: Option<String>,
    pub genres: Option<Vec<String>>,
    pub studios: Option<Vec<String>>,
    pub people: Option<Vec<PersonEntry>>,
    pub labels: Option<Vec<String>>,
    pub locked_fields: Option<Vec<String>>,
    pub item_prefs: Option<serde_json::Value>,
    pub collection_ids: Option<Vec<String>>,
    pub metadata_locked: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyPlaybackPoint {
    pub date: String,
    pub plays: i64,
    pub bytes_sent: i64,
    pub duration_sec: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolBreakdown {
    pub protocol: String,
    pub plays: i64,
    pub bytes_sent: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopUserStat {
    pub user_id: String,
    pub username: String,
    pub plays: i64,
    pub duration_sec: i64,
    pub bytes_sent: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopItemStat {
    pub item_id: String,
    pub title: String,
    pub item_type: String,
    pub plays: i64,
    pub duration_sec: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DashboardAnalytics {
    pub days: u32,
    pub summary: PlaybackStatsSummary,
    pub daily: Vec<DailyPlaybackPoint>,
    pub protocols: Vec<ProtocolBreakdown>,
    pub top_users: Vec<TopUserStat>,
    pub top_items: Vec<TopItemStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub tmdb_api_key: String,
    #[serde(default = "default_tmdb_api_base")]
    pub tmdb_api_base: String,
    #[serde(default = "default_tmdb_image_base")]
    pub tmdb_image_base: String,
    #[serde(default)]
    pub http_proxy: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub scan_interval_minutes: u32,
    #[serde(default)]
    pub gdm_enabled: bool,
    #[serde(default = "default_true")]
    pub enable_ffprobe: bool,

    // 常规
    #[serde(default)]
    pub friendly_name: String,
    #[serde(default)]
    pub log_debug: bool,
    #[serde(default)]
    pub log_verbose: bool,
    #[serde(default = "default_log_max_files")]
    pub log_max_files: u32,

    // 远程访问
    #[serde(default)]
    pub remote_access_enabled: bool,
    #[serde(default)]
    pub public_url: String,
    #[serde(default)]
    pub public_port: u16,

    // 媒体库
    #[serde(default)]
    pub auto_scan_on_change: bool,
    #[serde(default = "default_true")]
    pub partial_scan_on_change: bool,
    #[serde(default = "default_true")]
    pub auto_empty_trash: bool,
    #[serde(default)]
    pub allow_media_deletion: bool,
    #[serde(default = "default_watched_threshold")]
    pub watched_threshold_percent: u8,
    #[serde(default)]
    pub custom_ignore_patterns: String,

    // 网络
    #[serde(default = "default_lan_networks")]
    pub lan_networks: String,
    #[serde(default)]
    pub allowed_networks_no_auth: String,
    #[serde(default)]
    pub custom_connections: String,
    #[serde(default = "default_true")]
    pub webhooks_enabled: bool,

    // 元数据代理
    #[serde(default = "default_true")]
    pub prefer_local_assets: bool,
    #[serde(default = "default_true")]
    pub enable_public_fallback: bool,

    // Plex 默认刮削服务（tv.plex.agents.movie / tv.plex.agents.series → tv.plex.provider.metadata）
    #[serde(default = "default_true")]
    pub plex_metadata_enabled: bool,
    #[serde(default = "default_plex_metadata_url")]
    pub plex_metadata_url: String,
    #[serde(default)]
    pub plex_metadata_token: String,
    #[serde(default = "default_plex_country")]
    pub plex_metadata_country: String,
    #[serde(default = "default_plex_ratings_source")]
    pub plex_ratings_source: String,
    #[serde(default = "default_plex_show_ordering")]
    pub plex_show_ordering: String,
    #[serde(default)]
    pub plex_use_original_title: bool,
    #[serde(default = "default_true")]
    pub plex_localized_artwork: bool,
    #[serde(default)]
    pub plex_include_adult: bool,

    // 在线字幕搜索（留空时自动启用免 Key 的迅雷 / 射手 / SubtitleCat 源）
    #[serde(default)]
    pub opensubtitles_api_key: String,
    #[serde(default)]
    pub assrt_token: String,

    // 语言
    #[serde(default = "default_short_lang")]
    pub default_audio_language: String,
    #[serde(default = "default_short_lang")]
    pub default_subtitle_language: String,
    #[serde(default = "default_subtitle_mode")]
    pub default_subtitle_mode: u8,
    #[serde(default = "default_true")]
    pub auto_select_audio: bool,

    // Butler 计划任务
    #[serde(default = "default_butler_start")]
    pub butler_start_hour: u8,
    #[serde(default = "default_butler_end")]
    pub butler_end_hour: u8,
    #[serde(default = "default_true")]
    pub butler_backup_db: bool,
    #[serde(default = "default_butler_backup_keep")]
    pub butler_backup_keep: u32,
    #[serde(default = "default_true")]
    pub butler_optimize_db: bool,
    #[serde(default = "default_true")]
    pub butler_cleanup_thumbs: bool,
    #[serde(default = "default_thumb_cache_max_mb")]
    pub thumb_cache_max_mb: u64,
    #[serde(default = "default_true")]
    pub butler_cleanup_sessions: bool,
    #[serde(default)]
    pub butler_refresh_metadata: bool,
    #[serde(default = "default_true")]
    pub butler_empty_trash: bool,

    // 花絮与合集
    #[serde(default = "default_true")]
    pub auto_collections_enabled: bool,
    #[serde(default = "default_min_collection_size")]
    pub min_collection_size: u32,
    #[serde(default = "default_true")]
    pub detect_local_extras: bool,

    // NFO 与本地海报可选回写（默认关闭，不污染用户磁盘）
    #[serde(default)]
    pub write_nfo_on_save: bool,
    #[serde(default)]
    pub write_artwork_on_export: bool,

    // GitHub 自动更新
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    #[serde(default)]
    pub auto_update_install: bool,
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    #[serde(default = "default_update_github_repo")]
    pub update_github_repo: String,
    #[serde(default)]
    pub update_github_proxy: String,
    #[serde(default = "default_update_check_interval_hours")]
    pub update_check_interval_hours: u32,
}

fn default_update_channel() -> String {
    "stable".to_string()
}

fn default_update_github_repo() -> String {
    "lubezhang/qnap-media-hub".to_string()
}

fn default_update_check_interval_hours() -> u32 {
    24
}

fn default_tmdb_api_base() -> String {
    "https://api.themoviedb.org/3".to_string()
}

fn default_tmdb_image_base() -> String {
    "https://image.tmdb.org/t/p".to_string()
}

fn default_language() -> String {
    crate::core::dict::DEFAULT_SCRAPE_LANGUAGE.to_string()
}

fn default_thumb_cache_max_mb() -> u64 {
    512
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            tmdb_api_key: String::new(),
            tmdb_api_base: default_tmdb_api_base(),
            tmdb_image_base: default_tmdb_image_base(),
            http_proxy: String::new(),
            language: default_language(),
            scan_interval_minutes: 0,
            gdm_enabled: false,
            enable_ffprobe: true,
            friendly_name: String::new(),
            log_debug: false,
            log_verbose: false,
            log_max_files: default_log_max_files(),
            remote_access_enabled: false,
            public_url: String::new(),
            public_port: 0,
            auto_scan_on_change: true,
            partial_scan_on_change: true,
            auto_empty_trash: true,
            allow_media_deletion: false,
            watched_threshold_percent: default_watched_threshold(),
            custom_ignore_patterns: String::new(),
            lan_networks: default_lan_networks(),
            allowed_networks_no_auth: String::new(),
            custom_connections: String::new(),
            webhooks_enabled: true,
            prefer_local_assets: true,
            enable_public_fallback: true,
            plex_metadata_enabled: true,
            plex_metadata_url: default_plex_metadata_url(),
            plex_metadata_token: String::new(),
            plex_metadata_country: default_plex_country(),
            plex_ratings_source: default_plex_ratings_source(),
            plex_show_ordering: default_plex_show_ordering(),
            plex_use_original_title: false,
            plex_localized_artwork: true,
            plex_include_adult: false,
            opensubtitles_api_key: String::new(),
            assrt_token: String::new(),
            default_audio_language: default_short_lang(),
            default_subtitle_language: default_short_lang(),
            default_subtitle_mode: default_subtitle_mode(),
            auto_select_audio: true,
            butler_start_hour: default_butler_start(),
            butler_end_hour: default_butler_end(),
            butler_backup_db: true,
            butler_backup_keep: default_butler_backup_keep(),
            butler_optimize_db: true,
            butler_cleanup_thumbs: true,
            thumb_cache_max_mb: default_thumb_cache_max_mb(),
            butler_cleanup_sessions: true,
            butler_refresh_metadata: false,
            butler_empty_trash: true,
            auto_collections_enabled: true,
            min_collection_size: default_min_collection_size(),
            detect_local_extras: true,
            write_nfo_on_save: false,
            write_artwork_on_export: false,
            auto_update_enabled: true,
            auto_update_install: false,
            update_channel: default_update_channel(),
            update_github_repo: default_update_github_repo(),
            update_github_proxy: String::new(),
            update_check_interval_hours: default_update_check_interval_hours(),
        }
    }
}

/// 将季号格式化为标准中文季名：`<= 0 -> "特别篇"`，`1..=99 -> "第一季".."第九十九季"`，`>= 100 -> "第{n}季"`。
pub fn format_season_title(season_num: i32) -> String {
    if season_num <= 0 {
        return "特别篇".to_string();
    }
    if season_num >= 100 {
        return format!("第{season_num}季");
    }
    const DIGITS: [&str; 10] = ["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    let tens = (season_num / 10) as usize;
    let ones = (season_num % 10) as usize;
    let cn = match (tens, ones) {
        (0, o) => DIGITS[o].to_string(),
        (1, 0) => "十".to_string(),
        (1, o) => format!("十{}", DIGITS[o]),
        (t, 0) => format!("{}十", DIGITS[t]),
        (t, o) => format!("{}十{}", DIGITS[t], DIGITS[o]),
    };
    format!("第{cn}季")
}

/// 生成季排序键：正片季按 4 位数字升序（`0001`, `0002`, ..., `0010`），特别篇（`<= 0`）置尾（`9999`）。
pub fn format_season_sort_title(season_num: i32) -> String {
    if season_num <= 0 {
        "9999".to_string()
    } else {
        format!("{season_num:04}")
    }
}

/// 判断季标题是否为通用占位名（为空、`特别篇`/`Specials`、`Season N`、`第N季`/`第X季`）。
pub fn is_generic_season_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    if t == "特别篇" || lower == "specials" || lower == "special" {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("season") {
        let num = rest.trim();
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    if let Some(inner) = t.strip_prefix('第').and_then(|s| s.strip_suffix('季')) {
        let inner = inner.trim();
        if !inner.is_empty()
            && inner.chars().all(|c| {
                c.is_ascii_digit()
                    || c.is_whitespace()
                    || matches!(c, '零' | '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十' | '百')
            })
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod season_title_tests {
    use super::*;

    #[test]
    fn formats_and_detects_season_titles() {
        assert_eq!(format_season_title(0), "特别篇");
        assert_eq!(format_season_title(1), "第一季");
        assert_eq!(format_season_title(2), "第二季");
        assert_eq!(format_season_title(9), "第九季");
        assert_eq!(format_season_title(10), "第十季");
        assert_eq!(format_season_title(11), "第十一季");
        assert_eq!(format_season_title(19), "第十九季");
        assert_eq!(format_season_title(20), "第二十季");
        assert_eq!(format_season_title(25), "第二十五季");
        assert_eq!(format_season_title(99), "第九十九季");
        assert_eq!(format_season_title(100), "第100季");

        assert_eq!(format_season_sort_title(0), "9999");
        assert_eq!(format_season_sort_title(1), "0001");
        assert_eq!(format_season_sort_title(10), "0010");

        assert!(is_generic_season_title(""));
        assert!(is_generic_season_title("特别篇"));
        assert!(is_generic_season_title("Specials"));
        assert!(is_generic_season_title("Season 1"));
        assert!(is_generic_season_title("season 12"));
        assert!(is_generic_season_title("第 1 季"));
        assert!(is_generic_season_title("第一季"));
        assert!(is_generic_season_title("第二十五季"));
        assert!(!is_generic_season_title("立志篇"));
        assert!(!is_generic_season_title("无限列车篇"));
        assert!(!is_generic_season_title("第一季：黎明前"));
    }
}
