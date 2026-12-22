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
    pub token_preview: String,
    pub user_id: String,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub client_name: Option<String>,
    pub protocol: String,
    pub last_used_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryRecord {
    pub id: String,
    pub name: String,
    pub collection_type: String,
    pub paths: Vec<String>,
    pub prefer_nfo: bool,
    pub enable_watch: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonEntry {
    pub name: String,
    pub role: Option<String>,
    pub person_type: String,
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
    pub metadata_locked: bool,
    pub genres: Vec<String>,
    pub people: Vec<PersonEntry>,
    pub studios: Vec<String>,
    pub image_paths: ImagePaths,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub tmdb_api_key: String,
    #[serde(default)]
    pub metadata_proxy_url: String,
    #[serde(default)]
    pub metadata_proxy_token: String,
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
}

fn default_tmdb_api_base() -> String {
    "https://api.themoviedb.org/3".to_string()
}

fn default_tmdb_image_base() -> String {
    "https://image.tmdb.org/t/p".to_string()
}

fn default_language() -> String {
    "zh-CN".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            tmdb_api_key: String::new(),
            metadata_proxy_url: String::new(),
            metadata_proxy_token: String::new(),
            tmdb_api_base: default_tmdb_api_base(),
            tmdb_image_base: default_tmdb_image_base(),
            http_proxy: String::new(),
            language: default_language(),
            scan_interval_minutes: 0,
            gdm_enabled: false,
            enable_ffprobe: true,
        }
    }
}
