pub const INIT_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id            TEXT PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    is_admin      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS access_tokens (
    token        TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id    TEXT,
    device_name  TEXT,
    client_name  TEXT,
    last_used_at TEXT NOT NULL,
    created_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS libraries (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    collection_type TEXT NOT NULL,
    paths_json      TEXT NOT NULL,
    prefer_nfo      INTEGER NOT NULL DEFAULT 1,
    enable_watch    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_items (
    id              TEXT PRIMARY KEY,
    library_id      TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    parent_id       TEXT,
    series_id       TEXT,
    item_type       TEXT NOT NULL,
    title           TEXT NOT NULL,
    original_title  TEXT,
    sort_title      TEXT NOT NULL,
    year            INTEGER,
    overview        TEXT,
    premiere_date   TEXT,
    runtime_ticks   INTEGER,
    rating          REAL,
    season_number   INTEGER,
    episode_number  INTEGER,
    tmdb_id         TEXT,
    imdb_id         TEXT,
    metadata_locked INTEGER NOT NULL DEFAULT 0,
    genres_json     TEXT NOT NULL DEFAULT '[]',
    people_json     TEXT NOT NULL DEFAULT '[]',
    studios_json    TEXT NOT NULL DEFAULT '[]',
    image_paths_json TEXT NOT NULL DEFAULT '{}',
    date_added      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_files (
    id            TEXT PRIMARY KEY,
    item_id       TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    path          TEXT NOT NULL UNIQUE,
    size          INTEGER NOT NULL,
    mtime_ms      INTEGER NOT NULL,
    container     TEXT NOT NULL,
    version_label TEXT,
    fingerprint   TEXT NOT NULL,
    probe_status  TEXT NOT NULL DEFAULT 'light',
    last_seen_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_streams (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    file_id      TEXT NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    stream_index INTEGER NOT NULL,
    stream_type  TEXT NOT NULL,
    codec        TEXT,
    language     TEXT,
    title        TEXT,
    width        INTEGER,
    height       INTEGER,
    bit_depth    INTEGER,
    video_range  TEXT,
    channels     INTEGER,
    is_default   INTEGER NOT NULL DEFAULT 0,
    is_forced    INTEGER NOT NULL DEFAULT 0,
    is_external  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS external_subtitles (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    file_id      TEXT NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    sub_index    INTEGER NOT NULL,
    path         TEXT NOT NULL,
    format       TEXT NOT NULL,
    language     TEXT,
    title        TEXT,
    is_forced    INTEGER NOT NULL DEFAULT 0,
    is_default   INTEGER NOT NULL DEFAULT 0,
    size         INTEGER NOT NULL,
    mtime_ms     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS user_item_data (
    user_id        TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id        TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    position_ticks INTEGER NOT NULL DEFAULT 0,
    played         INTEGER NOT NULL DEFAULT 0,
    play_count     INTEGER NOT NULL DEFAULT 0,
    is_favorite    INTEGER NOT NULL DEFAULT 0,
    last_played_at TEXT,
    updated_at     TEXT NOT NULL,
    PRIMARY KEY (user_id, item_id)
);

CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scan_jobs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    library_id      TEXT,
    status          TEXT NOT NULL,
    total_files     INTEGER NOT NULL DEFAULT 0,
    processed_files INTEGER NOT NULL DEFAULT 0,
    matched_count   INTEGER NOT NULL DEFAULT 0,
    failed_count    INTEGER NOT NULL DEFAULT 0,
    started_at      TEXT NOT NULL,
    finished_at     TEXT,
    error_message   TEXT
);

CREATE INDEX IF NOT EXISTS idx_media_items_library_type ON media_items(library_id, item_type);
CREATE INDEX IF NOT EXISTS idx_media_items_parent ON media_items(parent_id, season_number, episode_number);
CREATE INDEX IF NOT EXISTS idx_media_items_series ON media_items(series_id, season_number, episode_number);
CREATE INDEX IF NOT EXISTS idx_media_items_date_added ON media_items(date_added DESC);
CREATE INDEX IF NOT EXISTS idx_media_files_item ON media_files(item_id);
CREATE INDEX IF NOT EXISTS idx_media_streams_file ON media_streams(file_id, stream_index);
CREATE INDEX IF NOT EXISTS idx_external_subtitles_file ON external_subtitles(file_id, sub_index);
CREATE INDEX IF NOT EXISTS idx_user_item_data_resume ON user_item_data(user_id, played, position_ticks);
"#;
