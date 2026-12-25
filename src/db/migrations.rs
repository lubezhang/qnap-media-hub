use rusqlite::{params, Connection};

use crate::db::now_iso;

pub const LATEST_SCHEMA_VERSION: i32 = 11;

pub fn run_migrations(conn: &mut Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
        );",
    )
    .map_err(|e| format!("创建 schema_migrations 表失败: {e}"))?;

    let has_v1: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_v1 == 0 {
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            params![now_iso()],
        )
        .map_err(|e| format!("记录 schema v1 失败: {e}"))?;
    }

    let current_version: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 1) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .unwrap_or(1);

    if current_version < 2 {
        migrate_v2(conn)?;
    }
    if current_version < 3 {
        migrate_v3(conn)?;
    }
    if current_version < 4 {
        migrate_v4(conn)?;
    }
    if current_version < 5 {
        migrate_v5(conn)?;
    }
    if current_version < 6 {
        migrate_v6(conn)?;
    }
    if current_version < 7 {
        migrate_v7(conn)?;
    }
    if current_version < 8 {
        migrate_v8(conn)?;
    }
    if current_version < 9 {
        migrate_v9(conn)?;
    }
    if current_version < 10 {
        migrate_v10(conn)?;
    }
    if current_version < 11 {
        migrate_v11(conn)?;
    }
    Ok(())
}

fn migrate_v2(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v2 迁移事务失败: {e}"))?;

    tx.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS user_library_permissions (
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, library_id)
);

CREATE TABLE IF NOT EXISTS collections (
    id                 TEXT PRIMARY KEY,
    library_id         TEXT REFERENCES libraries(id) ON DELETE CASCADE,
    name               TEXT NOT NULL,
    sort_name          TEXT NOT NULL,
    overview           TEXT,
    tmdb_collection_id TEXT,
    poster_path        TEXT,
    is_manual          INTEGER NOT NULL DEFAULT 0,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS collection_items (
    collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
    item_id       TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    sort_order    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (collection_id, item_id)
);

CREATE TABLE IF NOT EXISTS playlists (
    id            TEXT PRIMARY KEY,
    owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    summary       TEXT,
    playlist_type TEXT NOT NULL DEFAULT 'video',
    is_public     INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_items (
    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    item_id     TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, position)
);

CREATE TABLE IF NOT EXISTS playback_history (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id              TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id              TEXT NOT NULL,
    client_name          TEXT,
    device_name          TEXT,
    protocol             TEXT NOT NULL DEFAULT 'jellyfin',
    play_method          TEXT NOT NULL DEFAULT 'DirectPlay',
    bytes_sent           INTEGER NOT NULL DEFAULT 0,
    duration_watched_sec INTEGER NOT NULL DEFAULT 0,
    started_at           TEXT NOT NULL,
    stopped_at           TEXT
);

CREATE INDEX IF NOT EXISTS idx_user_lib_perm_user ON user_library_permissions(user_id);
CREATE INDEX IF NOT EXISTS idx_collections_library ON collections(library_id);
CREATE INDEX IF NOT EXISTS idx_collection_items_item ON collection_items(item_id);
CREATE INDEX IF NOT EXISTS idx_playlists_owner ON playlists(owner_user_id);
CREATE INDEX IF NOT EXISTS idx_playback_history_user_time ON playback_history(user_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_playback_history_item ON playback_history(item_id);
"#,
    )
    .map_err(|e| format!("执行 v2 迁移建表失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v2 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v2 迁移事务失败: {e}"))?;
    Ok(())
}

fn migrate_v3(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v3 迁移事务失败: {e}"))?;

    // media_files 增量列
    for (col, ddl) in [
        ("duration_ms", "INTEGER"),
        ("bitrate", "INTEGER"),
        ("video_codec", "TEXT"),
        ("audio_codec", "TEXT"),
        ("width", "INTEGER"),
        ("height", "INTEGER"),
        ("chapters_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("probed_at", "TEXT"),
    ] {
        add_column_if_missing(&tx, "media_files", col, ddl)?;
    }

    // media_streams 增量列
    for (col, ddl) in [
        ("profile", "TEXT"),
        ("color_transfer", "TEXT"),
        ("color_primaries", "TEXT"),
        ("channel_layout", "TEXT"),
        ("codec_long_name", "TEXT"),
    ] {
        add_column_if_missing(&tx, "media_streams", col, ddl)?;
    }

    // access_tokens 增量列
    add_column_if_missing(
        &tx,
        "access_tokens",
        "protocol",
        "TEXT NOT NULL DEFAULT 'jellyfin'",
    )?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v3 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v3 迁移事务失败: {e}"))?;
    Ok(())
}

fn migrate_v4(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v4 迁移事务失败: {e}"))?;

    tx.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS webhooks (
    id                TEXT PRIMARY KEY,
    user_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name              TEXT NOT NULL DEFAULT '',
    url               TEXT NOT NULL,
    events_json       TEXT NOT NULL DEFAULT '["media.play","media.pause","media.stop","media.scrobble","library.new"]',
    enabled           INTEGER NOT NULL DEFAULT 1,
    last_status       INTEGER,
    last_error        TEXT,
    last_triggered_at TEXT,
    created_at        TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS alerts_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    level      TEXT NOT NULL,
    category   TEXT NOT NULL,
    title      TEXT NOT NULL,
    detail     TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user_preferences (
    user_id                     TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    preferred_audio_language    TEXT NOT NULL DEFAULT 'zh',
    preferred_subtitle_language TEXT NOT NULL DEFAULT 'zh',
    subtitle_mode               INTEGER NOT NULL DEFAULT 1,
    auto_select_audio           INTEGER NOT NULL DEFAULT 1,
    web_prefs_json              TEXT NOT NULL DEFAULT '{}',
    updated_at                  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_alerts_log_time ON alerts_log(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_webhooks_user ON webhooks(user_id);
"#,
    )
    .map_err(|e| format!("执行 v4 迁移建表失败: {e}"))?;

    // media_items 增量列
    for (col, ddl) in [
        ("trashed_at", "TEXT"),
        ("tagline", "TEXT"),
        ("content_rating", "TEXT"),
    ] {
        add_column_if_missing(&tx, "media_items", col, ddl)?;
    }

    // libraries 增量列
    for (col, ddl) in [
        ("language", "TEXT"),
        ("auto_collections", "INTEGER NOT NULL DEFAULT 1"),
        ("hidden_from_home", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        add_column_if_missing(&tx, "libraries", col, ddl)?;
    }

    // access_tokens 增量列 + 历史行回填
    add_column_if_missing(&tx, "access_tokens", "token_id", "TEXT")?;
    tx.execute(
        "UPDATE access_tokens SET token_id = lower(hex(randomblob(8))) WHERE token_id IS NULL OR token_id = ''",
        [],
    )
    .map_err(|e| format!("回填 access_tokens.token_id 失败: {e}"))?;
    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_access_tokens_id ON access_tokens(token_id)",
        [],
    )
    .map_err(|e| format!("创建 access_tokens.token_id 索引失败: {e}"))?;
    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_media_items_trashed ON media_items(library_id, trashed_at)",
        [],
    )
    .map_err(|e| format!("创建 media_items.trashed_at 索引失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (4, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v4 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v4 迁移事务失败: {e}"))?;
    Ok(())
}

fn migrate_v5(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v5 迁移事务失败: {e}"))?;

    for (col, ddl) in [
        ("locked_fields_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("labels_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("item_prefs_json", "TEXT NOT NULL DEFAULT '{}'"),
    ] {
        add_column_if_missing(&tx, "media_items", col, ddl)?;
    }

    tx.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS user_media_stream_prefs (
    user_id             TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    file_id             TEXT NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    audio_stream_index  INTEGER,
    subtitle_stream_key TEXT,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (user_id, file_id)
);

CREATE INDEX IF NOT EXISTS idx_user_stream_prefs_file ON user_media_stream_prefs(file_id);
"#,
    )
    .map_err(|e| format!("执行 v5 迁移建表失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (5, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v5 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v5 迁移事务失败: {e}"))?;
    Ok(())
}

fn migrate_v6(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v6 迁移事务失败: {e}"))?;

    for (col, ddl) in [
        ("agent", "TEXT NOT NULL DEFAULT 'auto'"),
        ("agent_prefs_json", "TEXT NOT NULL DEFAULT '{}'"),
    ] {
        add_column_if_missing(&tx, "libraries", col, ddl)?;
    }

    add_column_if_missing(&tx, "media_items", "plex_guid", "TEXT")?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (6, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v6 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v6 迁移事务失败: {e}"))?;
    Ok(())
}

fn migrate_v7(conn: &Connection) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 v7 迁移事务失败: {e}"))?;

    // 1. 大库高频复合索引与外键/外部 ID 索引
    tx.execute_batch(
        r#"
CREATE INDEX IF NOT EXISTS idx_media_items_lib_trash_type_sort
    ON media_items(library_id, trashed_at, item_type, sort_title);
CREATE INDEX IF NOT EXISTS idx_media_items_lib_trash_type_added
    ON media_items(library_id, trashed_at, item_type, date_added DESC);
CREATE INDEX IF NOT EXISTS idx_media_items_type_trash_added
    ON media_items(item_type, trashed_at, date_added DESC);
CREATE INDEX IF NOT EXISTS idx_media_items_tmdb
    ON media_items(tmdb_id) WHERE tmdb_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_items_imdb
    ON media_items(imdb_id) WHERE imdb_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_items_plex_guid
    ON media_items(plex_guid) WHERE plex_guid IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_files_item_seen
    ON media_files(item_id, last_seen_at);
CREATE INDEX IF NOT EXISTS idx_user_item_data_item_user
    ON user_item_data(item_id, user_id, played);
"#,
    )
    .map_err(|e| format!("创建 v7 复合索引失败: {e}"))?;

    // 2. SQLite FTS5 trigram 全文搜索表（支持中英文 3+ 字符子串秒级检索）
    tx.execute_batch(
        r#"
CREATE VIRTUAL TABLE IF NOT EXISTS media_items_fts USING fts5(
    item_id UNINDEXED,
    title,
    original_title,
    people_json,
    tokenize = 'trigram'
);

DROP TRIGGER IF EXISTS trg_media_items_fts_ai;
DROP TRIGGER IF EXISTS trg_media_items_fts_au;
DROP TRIGGER IF EXISTS trg_media_items_fts_ad;

CREATE TRIGGER trg_media_items_fts_ai AFTER INSERT ON media_items
BEGIN
    DELETE FROM media_items_fts WHERE item_id = NEW.id;
    INSERT INTO media_items_fts(item_id, title, original_title, people_json)
    VALUES (NEW.id, NEW.title, COALESCE(NEW.original_title, ''), COALESCE(NEW.people_json, ''));
END;

CREATE TRIGGER trg_media_items_fts_au AFTER UPDATE OF title, original_title, people_json ON media_items
BEGIN
    DELETE FROM media_items_fts WHERE item_id = OLD.id;
    INSERT INTO media_items_fts(item_id, title, original_title, people_json)
    VALUES (NEW.id, NEW.title, COALESCE(NEW.original_title, ''), COALESCE(NEW.people_json, ''));
END;

CREATE TRIGGER trg_media_items_fts_ad AFTER DELETE ON media_items
BEGIN
    DELETE FROM media_items_fts WHERE item_id = OLD.id;
END;

DELETE FROM media_items_fts;
INSERT INTO media_items_fts(item_id, title, original_title, people_json)
SELECT id, title, COALESCE(original_title, ''), COALESCE(people_json, '') FROM media_items;
"#,
    )
    .map_err(|e| format!("初始化 v7 FTS5 全文索引失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (7, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v7 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v7 迁移事务失败: {e}"))?;
    Ok(())
}

/// v8：将 FTS5 触发器切换为按 `media_items.rowid` $O(\log N)$ 定位删除/更新，并补齐高频缺失索引。
fn migrate_v8(conn: &mut Connection) -> Result<(), String> {
    let tx = conn
        .transaction()
        .map_err(|e| format!("开启 v8 迁移事务失败: {e}"))?;

    tx.execute_batch(
        r#"
CREATE INDEX IF NOT EXISTS idx_playback_history_started_at
    ON playback_history(started_at);
CREATE INDEX IF NOT EXISTS idx_playlist_items_item_id
    ON playlist_items(item_id);
CREATE INDEX IF NOT EXISTS idx_access_tokens_user_last_used
    ON access_tokens(user_id, last_used_at DESC);

DROP TRIGGER IF EXISTS trg_media_items_fts_ai;
DROP TRIGGER IF EXISTS trg_media_items_fts_au;
DROP TRIGGER IF EXISTS trg_media_items_fts_ad;
DROP TABLE IF EXISTS media_items_fts;

CREATE VIRTUAL TABLE media_items_fts USING fts5(
    item_id UNINDEXED,
    title,
    original_title,
    people_json,
    tokenize = 'trigram'
);

INSERT INTO media_items_fts(rowid, item_id, title, original_title, people_json)
SELECT rowid, id, title, COALESCE(original_title, ''), COALESCE(people_json, '') FROM media_items;

CREATE TRIGGER trg_media_items_fts_ai AFTER INSERT ON media_items
BEGIN
    INSERT INTO media_items_fts(rowid, item_id, title, original_title, people_json)
    VALUES (NEW.rowid, NEW.id, NEW.title, COALESCE(NEW.original_title, ''), COALESCE(NEW.people_json, ''));
END;

CREATE TRIGGER trg_media_items_fts_au AFTER UPDATE OF title, original_title, people_json ON media_items
BEGIN
    DELETE FROM media_items_fts WHERE rowid = OLD.rowid;
    INSERT INTO media_items_fts(rowid, item_id, title, original_title, people_json)
    VALUES (NEW.rowid, NEW.id, NEW.title, COALESCE(NEW.original_title, ''), COALESCE(NEW.people_json, ''));
END;

CREATE TRIGGER trg_media_items_fts_ad AFTER DELETE ON media_items
BEGIN
    DELETE FROM media_items_fts WHERE rowid = OLD.rowid;
END;
"#,
    )
    .map_err(|e| format!("执行 v8 FTS5 与索引迁移失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (8, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v8 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v8 迁移事务失败: {e}"))?;
    Ok(())
}

/// v9：补齐继续观看与父级子集遍历覆盖索引，消除全表扫描与临时排序。
fn migrate_v9(conn: &mut Connection) -> Result<(), String> {
    let tx = conn
        .transaction()
        .map_err(|e| format!("开启 v9 迁移事务失败: {e}"))?;

    tx.execute_batch(
        r#"
CREATE INDEX IF NOT EXISTS idx_user_item_data_resume_pos
    ON user_item_data(user_id, position_ticks, last_played_at DESC);
CREATE INDEX IF NOT EXISTS idx_media_items_parent_type_idx
    ON media_items(parent_id, trashed_at, item_type, season_number, episode_number);
"#,
    )
    .map_err(|e| format!("执行 v9 覆盖索引迁移失败: {e}"))?;

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (9, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v9 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v9 迁移事务失败: {e}"))?;
    Ok(())
}

/// v10：新增 `media_people`（演员/导演反查与相似推荐索引表）与 `media_extras`（本地花絮/预告片索引表）。
fn migrate_v10(conn: &mut Connection) -> Result<(), String> {
    let tx = conn
        .transaction()
        .map_err(|e| format!("开启 v10 迁移事务失败: {e}"))?;

    tx.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS media_people (
    item_id     TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    person_id   TEXT NOT NULL,
    person_name TEXT NOT NULL,
    person_type TEXT NOT NULL DEFAULT 'Actor',
    role        TEXT,
    thumb       TEXT,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (item_id, person_id, person_type)
);
CREATE INDEX IF NOT EXISTS idx_media_people_person_id ON media_people(person_id);
CREATE INDEX IF NOT EXISTS idx_media_people_name ON media_people(person_name COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS media_extras (
    id         TEXT PRIMARY KEY,
    item_id    TEXT NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    extra_type TEXT NOT NULL,
    title      TEXT NOT NULL,
    path       TEXT NOT NULL UNIQUE,
    size       INTEGER NOT NULL DEFAULT 0,
    mtime_ms   INTEGER NOT NULL DEFAULT 0,
    container  TEXT NOT NULL DEFAULT 'mp4',
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_media_extras_item_type ON media_extras(item_id, extra_type);
CREATE INDEX IF NOT EXISTS idx_media_extras_library ON media_extras(library_id);
"#,
    )
    .map_err(|e| format!("执行 v10 建表迁移失败: {e}"))?;

    // 回填存量 media_items.people_json 至 media_people
    let existing_people_rows: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, people_json FROM media_items
                 WHERE people_json IS NOT NULL AND people_json != '' AND people_json != '[]'",
            )
            .map_err(|e| format!("读取存量演职员失败: {e}"))?;
        let mapped = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| format!("遍历存量演职员失败: {e}"))?;
        mapped.flatten().collect()
    };
    {
        let mut ins = tx
            .prepare(
                "INSERT OR REPLACE INTO media_people (item_id, person_id, person_name, person_type, role, thumb, sort_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| format!("准备回填 media_people 语句失败: {e}"))?;
        for (item_id, people_json) in existing_people_rows {
            if let Ok(people) = serde_json::from_str::<Vec<crate::db::PersonEntry>>(&people_json) {
                for (idx, p) in people.into_iter().enumerate() {
                    let name = p.name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let pid = crate::db::canonical_person_id(name);
                    let ptype = if p.person_type.trim().is_empty() {
                        "Actor"
                    } else {
                        p.person_type.trim()
                    };
                    let _ = ins.execute(params![
                        item_id,
                        pid,
                        name,
                        ptype,
                        p.role,
                        p.thumb,
                        idx as i32
                    ]);
                }
            }
        }
    }

    tx.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (10, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v10 失败: {e}"))?;

    tx.commit()
        .map_err(|e| format!("提交 v10 迁移事务失败: {e}"))?;
    Ok(())
}

/// v11：记录存量季命名与误锁修复迁移版本（实际数据修正在 `Database::open` 中由 `normalize_existing_season_items_v11` 执行）。
fn migrate_v11(conn: &mut Connection) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (11, ?1)",
        params![now_iso()],
    )
    .map_err(|e| format!("记录 schema v11 失败: {e}"))?;
    Ok(())
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn
        .prepare(&pragma)
        .map_err(|e| format!("查询表结构失败 {table}: {e}"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("读取表结构失败 {table}: {e}"))?;
    for c in cols.flatten() {
        if c.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    ddl: &str,
) -> Result<(), String> {
    if column_exists(conn, table, column)? {
        return Ok(());
    }
    let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}");
    conn.execute(&sql, [])
        .map_err(|e| format!("执行 ALTER TABLE 失败 ({table}.{column}): {e}"))?;
    Ok(())
}

pub fn current_version(conn: &Connection) -> i32 {
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )
    .unwrap_or(0)
}
