use std::fs;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use qnap_media_hub::core::scheduler::enforce_dir_size_limit;
use qnap_media_hub::db::{
    now_iso, BatchLoadOpts, Database, ImagePaths, ItemQuery, MediaItemRecord, PersonEntry,
};
use rusqlite::params;
use tempfile::tempdir;

#[test]
fn schema_v7_migration_and_fts5_search() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v7_fts5.db");
    let db = Database::open(&db_path).expect("open db");
    assert_eq!(
        db.schema_version(),
        qnap_media_hub::db::migrations::LATEST_SCHEMA_VERSION,
        "schema 应已自动升级至最新版本"
    );

    let lib = db
        .create_library("Movies", "movies", &["/movies".to_string()], true)
        .expect("create lib");
    let admin = db.create_user("admin", "test_admin_pw", true).unwrap();

    let now = now_iso();
    let movies = vec![
        ("m1", "哪吒之魔童降世", Some("Ne Zha"), vec!["饺子", "吕艳婷"]),
        (
            "m2",
            "流浪地球",
            Some("The Wandering Earth"),
            vec!["吴京", "郭帆", "屈楚萧"],
        ),
        (
            "m3",
            "盗梦空间",
            Some("Inception"),
            vec!["Christopher Nolan", "Leonardo DiCaprio"],
        ),
        (
            "m4",
            r#"O'Brien "Director's Cut""#,
            Some(r#"Edge Case "Quote""#),
            vec!["Dylan O'Brien"],
        ),
    ];

    for (id, title, orig, cast) in movies {
        db.upsert_media_item(&MediaItemRecord {
            id: id.to_string(),
            library_id: lib.id.clone(),
            parent_id: Some(lib.id.clone()),
            series_id: None,
            item_type: "Movie".to_string(),
            title: title.to_string(),
            original_title: orig.map(str::to_string),
            sort_title: title.to_lowercase(),
            year: Some(2020),
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: Some(8.5),
            season_number: None,
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
            plex_guid: None,
            metadata_locked: false,
            genres: vec!["科幻".to_string()],
            people: cast
                .into_iter()
                .map(|n| PersonEntry {
                    name: n.to_string(),
                    role: Some("角色".to_string()),
                    person_type: "Actor".to_string(),
                    thumb: None,
                })
                .collect(),
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now.clone(),
        })
        .expect("upsert movie");
    }

    // 1. 1-2 字中文（LIKE 安全回退）
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("哪吒".to_string()),
                ..Default::default()
            },
        )
        .expect("2-char zh search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m1");

    // 2. 3+ 字中文（FTS5 trigram）
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("流浪地球".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 zh search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m2");

    // 3. 英文子串（FTS5 trigram 大小写不敏感）
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("inception".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 en search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m3");

    // 4. 特殊字符（双引号与撇号转义）
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some(r#"O'Brien "Director's"#.to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 quote escape search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m4");

    // 5. 演职员筛选（3+ 字 FTS5 预筛 + <3 字 LIKE 回退）
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                person: Some("Christopher Nolan".to_string()),
                ..Default::default()
            },
        )
        .expect("person fts5 search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m3");

    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                person: Some("吴京".to_string()),
                ..Default::default()
            },
        )
        .expect("person short like search");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m2");

    // 6. UPDATE 触发器同步验证
    let mut updated = db.get_media_item("m2").unwrap().unwrap();
    updated.title = "流浪地球终章".to_string();
    db.force_update_metadata(&updated).expect("update m2");
    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("终章".to_string()),
                ..Default::default()
            },
        )
        .expect("search updated title");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m2");

    let (res, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("地球终章".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 search updated title");
    assert_eq!(total, 1);
    assert_eq!(res[0].id, "m2");

    // 7. DELETE 触发器同步验证
    db.delete_media_item("m2").expect("delete m2");
    let (_, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("地球终章".to_string()),
                ..Default::default()
            },
        )
        .expect("search deleted title");
    assert_eq!(total, 0);
}

#[test]
fn scale_10k_items_search_batch_and_incremental_touch() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("scale_10k.db");
    let db = Database::open(&db_path).expect("open db");
    let lib = db
        .create_library("BigMovies", "movies", &["/big".to_string()], true)
        .expect("create lib");
    let admin = db.create_user("admin", "test_admin_pw", true).unwrap();
    let now = now_iso();

    let total_items: usize = 10_000;
    let seed_start = Instant::now();
    db.run_in_write_transaction(|tx| {
        let mut ins_item = tx
            .prepare(
                "INSERT INTO media_items (
                    id, library_id, parent_id, series_id, item_type, title, original_title, sort_title,
                    year, overview, premiere_date, runtime_ticks, rating, season_number, episode_number,
                    tmdb_id, imdb_id, metadata_locked, genres_json, people_json, studios_json,
                    image_paths_json, trashed_at, tagline, content_rating,
                    locked_fields_json, labels_json, item_prefs_json, date_added, updated_at, plex_guid
                 ) VALUES (
                    ?1, ?2, ?2, NULL, 'Movie', ?3, ?4, ?5,
                    ?6, NULL, NULL, 72000000000, 7.8, NULL, NULL,
                    ?7, NULL, 0, '[\"Drama\"]', ?8, '[]',
                    '{}', NULL, NULL, NULL,
                    '[]', '[]', '{}', ?9, ?9, NULL
                 )",
            )
            .map_err(|e| e.to_string())?;
        let mut ins_file = tx
            .prepare(
                "INSERT INTO media_files (
                    id, item_id, path, size, mtime_ms, container, version_label, fingerprint,
                    probe_status, last_seen_at
                 ) VALUES (?1, ?2, ?3, 1073741824, 1700000000000, 'mkv', NULL, ?4, 'probed', ?5)",
            )
            .map_err(|e| e.to_string())?;
        let mut ins_stream = tx
            .prepare(
                "INSERT INTO media_streams (
                    file_id, stream_index, stream_type, codec, language, width, height, is_default, is_forced, is_external
                 ) VALUES (?1, 0, 'Video', 'hevc', 'und', 3840, 2160, 1, 0, 0)",
            )
            .map_err(|e| e.to_string())?;
        let mut ins_sub = tx
            .prepare(
                "INSERT INTO external_subtitles (
                    file_id, sub_index, path, format, language, title, is_forced, is_default, size, mtime_ms
                 ) VALUES (?1, 100, ?2, 'srt', 'zh', '简体中文', 0, 1, 1024, 1700000000000)",
            )
            .map_err(|e| e.to_string())?;
        let mut ins_ud = tx
            .prepare(
                "INSERT INTO user_item_data (user_id, item_id, position_ticks, played, play_count, is_favorite, updated_at)
                 VALUES (?1, ?2, 1200000000, 0, 0, 0, ?3)",
            )
            .map_err(|e| e.to_string())?;

        for i in 0..total_items {
            let id = format!("item-{i:05}");
            let fid = format!("file-{i:05}");
            let (title, orig) = if i == 7777 {
                (
                    "星际穿越特别收藏版".to_string(),
                    "Interstellar Collector Edition".to_string(),
                )
            } else {
                (format!("电影标题样本 {i:05}"), format!("Sample Film {i:05}"))
            };
            let sort_title = format!("sample-{i:05}");
            let people_json = if i == 7777 {
                r#"[{"name":"Matthew McConaughey","role":"Cooper","person_type":"Actor"}]"#
            } else {
                r#"[{"name":"Actor Alpha","role":"Lead","person_type":"Actor"}]"#
            };
            let fpath = format!("/big/movie_{i:05}.mkv");
            let sub_path = format!("/big/movie_{i:05}.zh.srt");
            let fp = format!("1073741824:{i}");
            let tmdb = format!("{}", 100_000 + i);

            ins_item
                .execute(params![
                    id,
                    lib.id,
                    title,
                    orig,
                    sort_title,
                    1980 + (i % 45) as i32,
                    tmdb,
                    people_json,
                    now
                ])
                .map_err(|e| e.to_string())?;
            ins_file
                .execute(params![fid, id, fpath, fp, now])
                .map_err(|e| e.to_string())?;
            ins_stream.execute(params![fid]).map_err(|e| e.to_string())?;
            ins_sub
                .execute(params![fid, sub_path])
                .map_err(|e| e.to_string())?;
            ins_ud
                .execute(params![admin.id, id, now])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .expect("seed 10k items");
    let seed_ms = seed_start.elapsed().as_millis();

    // 1. FTS5 标题搜索基准
    let t_fts = Instant::now();
    let (hits, total) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                search_term: Some("星际穿越".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 search 10k");
    let fts_ms = t_fts.elapsed().as_millis();
    assert_eq!(total, 1);
    assert_eq!(hits[0].id, "item-07777");
    assert!(fts_ms < 500, "FTS5 检索耗时过高: {fts_ms}ms");

    // 2. 分页列表 100 条 + 批量预加载消除 N+1 基准
    let t_page = Instant::now();
    let (page, total_all) = db
        .query_items(
            &admin.id,
            &ItemQuery {
                library_id: Some(lib.id.clone()),
                limit: 100,
                start_index: 5000,
                ..Default::default()
            },
        )
        .expect("page query");
    let ctx = db
        .load_media_batch_context(
            &admin.id,
            &page,
            BatchLoadOpts {
                files_and_streams: true,
                subtitles: true,
                stream_prefs: true,
                unwatched_tree_counts: true,
                parent_series_titles: true,
            },
        )
        .expect("batch context");
    let page_ms = t_page.elapsed().as_millis();
    assert_eq!(total_all, total_items as i64);
    assert_eq!(page.len(), 100);
    assert_eq!(ctx.files_by_item.len(), 100);
    assert_eq!(ctx.streams_by_file.len(), 100);
    assert_eq!(ctx.subtitles_by_file.len(), 100);
    assert_eq!(ctx.user_data.len(), 100);
    assert!(page_ms < 500, "100条分页+批量预加载耗时过高: {page_ms}ms");

    // 3. 万级库指纹预加载 + 批量 touch 基准
    let t_fp = Instant::now();
    let fps = db
        .list_library_file_fingerprints(&lib.id)
        .expect("load fingerprints");
    let all_paths: Vec<String> = fps.keys().cloned().collect();
    let new_seen = "2099-01-01T00:00:00.000Z";
    let touched = db
        .batch_touch_media_files_seen(&all_paths, new_seen)
        .expect("batch touch");
    let fp_ms = t_fp.elapsed().as_millis();
    assert_eq!(fps.len(), total_items);
    assert_eq!(touched, total_items);
    assert!(fp_ms < 2000, "万级指纹预加载+批量touch耗时过高: {fp_ms}ms");

    println!(
        "[SCALE_10K] seed={seed_ms}ms | fts5_search={fts_ms}ms | page100_batch_load={page_ms}ms | fp_load_and_touch_10k={fp_ms}ms"
    );
}

#[test]
fn wal_read_pool_not_blocked_by_writer() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("wal_concurrency.db");
    let db = Database::open(&db_path).expect("open db");
    let lib = db
        .create_library("Test", "movies", &["/test".to_string()], true)
        .expect("create lib");
    let admin = db.create_user("admin", "test_admin_pw", true).unwrap();
    let now = now_iso();
    db.upsert_media_item(&MediaItemRecord {
        id: "w1".to_string(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".to_string(),
        title: "Concurrent Read Test".to_string(),
        original_title: None,
        sort_title: "concurrent".to_string(),
        year: Some(2024),
        overview: None,
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: None,
        episode_number: None,
        tmdb_id: None,
        imdb_id: None,
        plex_guid: None,
        metadata_locked: false,
        genres: vec![],
        people: vec![],
        studios: vec![],
        image_paths: ImagePaths::default(),
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now,
    })
    .expect("seed movie");

    let (tx_ready, rx_ready) = mpsc::channel();
    let db_writer = db.clone();
    let writer = thread::spawn(move || {
        db_writer
            .run_in_write_transaction(|tx| {
                tx.execute(
                    "UPDATE media_items SET rating = 9.9 WHERE id = 'w1'",
                    [],
                )
                .map_err(|e| e.to_string())?;
                tx_ready.send(()).unwrap();
                thread::sleep(Duration::from_millis(300));
                Ok(())
            })
            .expect("writer tx");
    });

    rx_ready.recv().expect("writer holding lock");
    let read_start = Instant::now();
    let item = db.get_media_item("w1").expect("concurrent get_media_item");
    let libs = db.list_libraries().expect("concurrent list_libraries");
    let (_, total) = db
        .query_items(&admin.id, &ItemQuery::default())
        .expect("concurrent query_items");
    let read_ms = read_start.elapsed().as_millis();

    writer.join().expect("writer join");
    assert!(item.is_some());
    assert_eq!(libs.len(), 1);
    assert_eq!(total, 1);
    assert!(
        read_ms < 200,
        "只读连接池被写事务阻塞了: read_ms={read_ms}ms (writer held 300ms)"
    );
    println!("[WAL_READ_POOL] concurrent_reads_during_300ms_write_tx={read_ms}ms");
}

#[test]
fn thumb_cache_lru_size_limit() {
    let dir = tempdir().expect("tempdir");
    let cache_dir = dir.path().join("thumbs");
    fs::create_dir_all(&cache_dir).expect("mkdir");

    // 创建 5 个各 100 字节的文件（共 500 字节），按修改时间从旧到新排列
    for i in 0..5u64 {
        let p = cache_dir.join(format!("t_{i}.jpg"));
        fs::write(&p, vec![b'a'; 100]).expect("write file");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 100);
        let f = fs::File::options().write(true).open(&p).expect("open file");
        f.set_modified(t).expect("set_modified");
    }

    // 上限 350 字节 -> 触发裁剪到 80% 水位（280 字节）-> 必须删掉最旧的 3 个（t_0, t_1, t_2），剩 200 字节
    let (removed, freed) = enforce_dir_size_limit(&cache_dir, 350);
    assert_eq!(removed, 3);
    assert_eq!(freed, 300);
    assert!(!cache_dir.join("t_0.jpg").exists());
    assert!(!cache_dir.join("t_1.jpg").exists());
    assert!(!cache_dir.join("t_2.jpg").exists());
    assert!(cache_dir.join("t_3.jpg").exists());
    assert!(cache_dir.join("t_4.jpg").exists());

    // 再次调用未超限，不删除
    let (removed2, freed2) = enforce_dir_size_limit(&cache_dir, 350);
    assert_eq!(removed2, 0);
    assert_eq!(freed2, 0);
}

#[test]
fn schema_v6_to_v7_upgrade_backfills_fts5() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v6.db");
    let lib_id: String;
    let admin_id: String;

    // 1. 初始化并插入存量数据
    {
        let db = Database::open(&db_path).expect("open db");
        let lib = db
            .create_library("LegacyMovies", "movies", &["/legacy".to_string()], true)
            .expect("create lib");
        lib_id = lib.id;
        admin_id = db.create_user("admin", "test_admin_pw", true).unwrap().id;
        let now = now_iso();
        db.upsert_media_item(&MediaItemRecord {
            id: "leg-1".to_string(),
            library_id: lib_id.clone(),
            parent_id: Some(lib_id.clone()),
            series_id: None,
            item_type: "Movie".to_string(),
            title: "卧虎藏龙典藏版".to_string(),
            original_title: Some("Crouching Tiger Hidden Dragon".to_string()),
            sort_title: "crouching".to_string(),
            year: Some(2000),
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: Some(8.4),
            season_number: None,
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
            plex_guid: None,
            metadata_locked: false,
            genres: vec!["武侠".to_string()],
            people: vec![PersonEntry {
                name: "周润发".to_string(),
                role: Some("李慕白".to_string()),
                person_type: "Actor".to_string(),
                thumb: None,
            }],
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: now.clone(),
            updated_at: now,
        })
        .expect("insert legacy item");
    }

    // 2. 用裸 SQLite 连接回退到模拟的 Schema v6 老库（移除 v7 标记、FTS5 表与触发器）
    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw open");
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS trg_media_items_fts_ai;
             DROP TRIGGER IF EXISTS trg_media_items_fts_au;
             DROP TRIGGER IF EXISTS trg_media_items_fts_ad;
             DROP TABLE IF EXISTS media_items_fts;
             DELETE FROM schema_migrations WHERE version >= 7;",
        )
        .expect("downgrade to v6");
    }

    // 3. 重新通过 Database::open 打开，验证自动升级至最新版本并回填 FTS5 存量数据
    let upgraded = Database::open(&db_path).expect("reopen and upgrade");
    assert_eq!(
        upgraded.schema_version(),
        qnap_media_hub::db::migrations::LATEST_SCHEMA_VERSION
    );

    let (hits, total) = upgraded
        .query_items(
            &admin_id,
            &ItemQuery {
                search_term: Some("卧虎藏龙".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 search legacy backfilled title");
    assert_eq!(total, 1);
    assert_eq!(hits[0].id, "leg-1");

    let (hits_person, total_person) = upgraded
        .query_items(
            &admin_id,
            &ItemQuery {
                person: Some("周润发".to_string()),
                ..Default::default()
            },
        )
        .expect("fts5 search legacy backfilled person");
    assert_eq!(total_person, 1);
    assert_eq!(hits_person[0].id, "leg-1");
}

#[tokio::test]
async fn offline_root_skips_stale_prune_and_preserves_library() {
    use qnap_media_hub::config::AppPaths;
    use qnap_media_hub::core::events::EventBus;
    use qnap_media_hub::core::scanner;
    use std::fs;

    let tmp = tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let media_dir = tmp.path().join("media_disk");
    fs::create_dir_all(&media_dir).unwrap();
    fs::write(media_dir.join("Inception.2010.1080p.mkv"), b"fake-video-bytes").unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.plex_metadata_enabled = false;
    settings.enable_public_fallback = false;
    settings.auto_empty_trash = true;
    db.save_settings(&settings).unwrap();

    let lib = db
        .create_library("OfflineTest", "movies", &[media_dir.to_string_lossy().to_string()], true)
        .unwrap();
    let bus = EventBus::new(64);
    let job1 = scanner::scan_library_with_probe(&db, &paths, &lib.id, None, Some(&bus))
        .await
        .unwrap();
    assert_eq!(job1.processed_files, 1);
    let counts_before = db.get_counts().unwrap();
    assert_eq!(counts_before.movies, 1);

    // 模拟挂盘断连：移除整个媒体根目录后再扫描，断言不得删除已有条目且产生告警
    fs::remove_dir_all(&media_dir).unwrap();
    let _job2 = scanner::scan_library_with_probe(&db, &paths, &lib.id, None, Some(&bus))
        .await
        .unwrap();
    let counts_after = db.get_counts().unwrap();
    assert_eq!(counts_after.movies, 1, "挂盘离线时绝不得清空现有媒体记录");
    let alerts = db.list_alerts(Some("warn"), Some("scanner"), 10).unwrap();
    assert!(
        alerts.iter().any(|a| a.title.contains("离线")),
        "挂盘离线跳过清理时应记录告警"
    );
}

#[test]
fn login_rate_limiter_normalizes_case() {
    let limiter = qnap_media_hub::api::LoginRateLimiter::default();
    for _ in 0..15 {
        limiter.record_failure("Admin:127.0.0.1");
    }
    assert!(limiter.is_blocked("admin:127.0.0.1"));
    assert!(limiter.is_blocked("ADMIN:127.0.0.1"));
    limiter.reset("AdMiN:127.0.0.1");
    assert!(!limiter.is_blocked("admin:127.0.0.1"));
}

#[test]
fn query_plan_uses_composite_index_without_temp_btree() {
    let tmp = tempdir().expect("tempdir");
    let db_path = tmp.path().join("plan.db");
    let db = Database::open(&db_path).unwrap();
    let lib = db
        .create_library("PlanLib", "movies", &["/movies".to_string()], true)
        .unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let mut stmt = conn
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT id FROM media_items
             WHERE library_id = ?1 AND trashed_at IS NULL AND item_type IN ('Movie')
             ORDER BY sort_title ASC
             LIMIT 100 OFFSET 0",
        )
        .unwrap();
    let details: Vec<String> = stmt
        .query_map(params![lib.id], |r| r.get::<_, String>(3))
        .unwrap()
        .flatten()
        .collect();
    let joined = details.join(" | ");
    assert!(
        joined.contains("idx_media_items_lib_trash_type_sort"),
        "expected composite index usage, got: {joined}"
    );
    assert!(
        !joined.contains("TEMP B-TREE"),
        "expected no temp B-tree sort, got: {joined}"
    );
}

#[tokio::test]
async fn http_gzip_compression_for_json_responses() {
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use qnap_media_hub::api::AppState;
    use qnap_media_hub::build_app;
    use qnap_media_hub::config::{AppConfig, AppPaths};
    use std::sync::Arc;
    use tower::ServiceExt;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    let app = build_app(AppState::new(
        Arc::new(AppConfig { port: 8699, ..cfg }),
        Arc::new(paths),
        db,
    ));

    let resp = app
        .oneshot(
            Request::get("/System/Info/Public")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let enc = resp
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(enc, "gzip", "JSON 响应应启用 gzip 压缩");
}
