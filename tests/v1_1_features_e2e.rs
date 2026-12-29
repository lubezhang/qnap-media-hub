use std::fs;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Path as AxumPath;
use axum::routing::get;
use axum::{Json, Router};
use http::{header, Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::AppPaths;
use qnap_media_hub::db::Database;

async fn collect_bytes(body: Body) -> Vec<u8> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        out.extend_from_slice(&chunk);
    }
    out
}

async fn send_json(
    app: &Router,
    req: Request<Body>,
) -> (StatusCode, http::HeaderMap, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = collect_bytes(resp.into_body()).await;
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!(
                "响应非 JSON (status={status}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, headers, val)
}

fn disable_scrapers(db: &Database) {
    if !db.has_admin_user().unwrap_or(false) {
        db.create_user("admin", "test_admin_pw", true).unwrap();
    }
    let mut s = db.get_settings().unwrap_or_default();
    s.plex_metadata_enabled = false;
    s.enable_public_fallback = false;
    db.save_settings(&s).unwrap();
}

#[tokio::test]
async fn scan_path_api_and_other_zero_write_amplification() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let tv_root = tmp.path().join("tv");
    let show_dir = tv_root.join("ShowA");
    let s1_dir = show_dir.join("Season 01");
    let other_root = tmp.path().join("home_videos");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&s1_dir).unwrap();
    fs::create_dir_all(&other_root).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(s1_dir.join("ShowA.S01E01.mkv"), b"EP1_VIDEO_DATA").unwrap();
    let home_video = other_root.join("trip_2025.mp4");
    fs::write(&home_video, b"HOME_VIDEO_DATA").unwrap();

    let paths = AppPaths::from_data_dir(data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    disable_scrapers(&db);
    let cfg = paths.load_or_create_config().unwrap();
    let app = build_app(AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db.clone()));

    let (_, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    let token = login["token"].as_str().unwrap().to_string();

    let (_, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "剧集",
                    "collection_type": "tvshows",
                    "paths": [tv_root.to_string_lossy()],
                    "prefer_nfo": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    // 越权路径必须返回 400
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan-path"))
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "path": outside_dir.to_string_lossy() }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 递归子目录局部扫描
    let (st, _, job) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan-path"))
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "path": show_dir.to_string_lossy() }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(job["processed_files"], 1);

    // Plex 标准 /library/sections/{id}/refresh?path=... 越权返回 400
    let (st, _, _) = send_json(
        &app,
        Request::get(format!(
            "/library/sections/{tv_lib_id}/refresh?path={}",
            urlencoding::encode(&outside_dir.to_string_lossy())
        ))
        .header("X-Plex-Token", &token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // other 库二次扫描 0 写放大验证（last_seen_at 不变更）
    let (_, _, other_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "家庭视频",
                    "collection_type": "other",
                    "paths": [other_root.to_string_lossy()],
                    "prefer_nfo": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    let other_lib_id = other_lib["id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{other_lib_id}/scan"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let first_seen = db
        .get_media_file_by_path(&home_video.to_string_lossy())
        .unwrap()
        .unwrap()
        .last_seen_at;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{other_lib_id}/scan"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let second_seen = db
        .get_media_file_by_path(&home_video.to_string_lossy())
        .unwrap()
        .unwrap()
        .last_seen_at;
    assert_eq!(first_seen, second_seen, "未变更的 other 库文件二次扫描不应写入 last_seen_at");
}

#[tokio::test]
async fn audit_center_and_nfo_export_work_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("movies");
    let tv_dir = tmp.path().join("tv");
    let m_a = movies_dir.join("MovieA (2020)");
    let m_b = movies_dir.join("MovieB (2020)");
    let s1 = tv_dir.join("GapShow").join("Season 01");
    fs::create_dir_all(&m_a).unwrap();
    fs::create_dir_all(&m_b).unwrap();
    fs::create_dir_all(&s1).unwrap();

    fs::write(m_a.join("DupMovie.2020.2160p.mkv"), vec![1u8; 4096]).unwrap();
    fs::write(
        m_a.join("movie.nfo"),
        r#"<movie><title>重复片测试</title><year>2020</year><uniqueid type="tmdb">999001</uniqueid></movie>"#,
    )
    .unwrap();
    fs::write(m_b.join("DupMovie.2020.1080p.mkv"), vec![2u8; 1024]).unwrap();
    fs::write(
        m_b.join("movie.nfo"),
        r#"<movie><title>重复片测试</title><year>2020</year><uniqueid type="tmdb">999001</uniqueid></movie>"#,
    )
    .unwrap();
    fs::write(movies_dir.join("Unmatched.Film.2022.mkv"), b"UNMATCHED_BYTES").unwrap();

    fs::write(s1.join("GapShow.S01E01.mkv"), b"E01").unwrap();
    fs::write(s1.join("GapShow.S01E03.mkv"), b"E03").unwrap();

    let paths = AppPaths::from_data_dir(data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    disable_scrapers(&db);
    let cfg = paths.load_or_create_config().unwrap();
    let app = build_app(AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db.clone()));

    let (_, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    let token = login["token"].as_str().unwrap().to_string();

    let (_, _, ml) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "name": "Movies", "collection_type": "movies", "paths": [movies_dir.to_string_lossy()], "prefer_nfo": true }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    let ml_id = ml["id"].as_str().unwrap().to_string();

    let (_, _, tl) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "name": "TV", "collection_type": "tvshows", "paths": [tv_dir.to_string_lossy()], "prefer_nfo": false }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    let tl_id = tl["id"].as_str().unwrap().to_string();

    let _ = send_json(&app, Request::post(format!("/api/admin/libraries/{ml_id}/scan")).header("X-Emby-Token", &token).body(Body::empty()).unwrap()).await;
    let _ = tl_id;
    let _ = send_json(&app, Request::post("/api/admin/scan").header("X-Emby-Token", &token).body(Body::empty()).unwrap()).await;

    // 体检 5 大维度验证
    let (st, _, audit_miss) = send_json(
        &app,
        Request::get("/api/admin/audit?tab=missing_episodes")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(audit_miss["summary"]["unmatched_count"].as_i64().unwrap() >= 2);
    assert!(audit_miss["summary"]["incomplete_count"].as_i64().unwrap() >= 2);
    assert!(audit_miss["summary"]["missing_subtitles_count"].as_i64().unwrap() >= 2);
    assert_eq!(audit_miss["items"][0]["missing_episodes"], json!([2]));

    let (st, _, audit_dup) = send_json(
        &app,
        Request::get("/api/admin/audit?tab=duplicates")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(audit_dup["summary"]["duplicate_groups_count"], 1);
    assert_eq!(audit_dup["summary"]["duplicate_reclaimable_bytes"], 1024);

    // 默认关闭 write_nfo_on_save 时，保存编辑不写新 NFO
    let unmatched_nfo = movies_dir.join("Unmatched.Film.2022.nfo");
    assert!(!unmatched_nfo.exists());

    // 手动导出单条 NFO
    let items = db.list_items_in_library(&ml_id).unwrap();
    let target = items.iter().find(|i| i.title.contains("Unmatched")).unwrap();
    let (st, _, exp) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{}/export-nfo", target.id))
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "include_artwork": false, "overwrite": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(exp["nfo_written"], 1);
    assert!(unmatched_nfo.exists());
    let nfo_xml = fs::read_to_string(&unmatched_nfo).unwrap();
    assert!(nfo_xml.contains("<movie>"));
}

#[tokio::test]
async fn db_restore_and_progress_migration_work() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let paths = AppPaths::from_data_dir(data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    disable_scrapers(&db);
    let cfg = paths.load_or_create_config().unwrap();
    let app = build_app(AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db.clone()));

    let (_, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    let token = login["token"].as_str().unwrap().to_string();

    // 创建一个库 + 电影用于进度迁移和还原验证
    let lib = db.create_library("Movies", "movies", &["/movies".to_string()], true).unwrap();
    let now = qnap_media_hub::db::now_iso();
    db.upsert_media_item(&qnap_media_hub::db::MediaItemRecord {
        id: "mov-1".to_string(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".to_string(),
        title: "星际穿越".to_string(),
        original_title: Some("Interstellar".to_string()),
        sort_title: "interstellar".to_string(),
        year: Some(2014),
        overview: None,
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: None,
        episode_number: None,
        tmdb_id: Some("157336".to_string()),
        imdb_id: Some("tt0816692".to_string()),
        plex_guid: None,
        metadata_locked: false,
        genres: vec![],
        people: vec![],
        studios: vec![],
        image_paths: Default::default(),
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: json!({}),
        date_added: now.clone(),
        updated_at: now,
    })
    .unwrap();

    // 1) Trakt 进度 dry_run + 真实导入 + 原生导出
    let trakt_payload = json!([
        {
            "movie": { "title": "Interstellar", "year": 2014, "ids": { "tmdb": 157336, "imdb": "tt0816692" } },
            "plays": 2,
            "last_watched_at": "2026-01-01T10:00:00Z"
        }
    ]);
    let (st, _, dry) = send_json(
        &app,
        Request::post("/api/admin/migration/progress/import")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "format": "auto", "dry_run": true, "data": trakt_payload }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dry["format_detected"], "trakt");
    assert_eq!(dry["matched"], 1);

    let (st, _, imp) = send_json(
        &app,
        Request::post("/api/admin/migration/progress/import")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "format": "auto", "dry_run": false, "data": trakt_payload }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(imp["updated"], 1);

    let (st, _, exported) = send_json(
        &app,
        Request::get("/api/admin/migration/progress/export")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(exported["items"].as_array().unwrap().len(), 1);

    // 2) 创建备份 -> 新增脏数据 -> 拒绝损坏文件 -> 安全还原恢复旧状态
    let (st, _, bak) = send_json(
        &app,
        Request::post("/api/admin/maintenance/backup-db")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bak_name = bak["name"].as_str().unwrap().to_string();

    db.create_library("TempDirtyLib", "movies", &["/dirty".to_string()], true).unwrap();
    assert_eq!(db.list_libraries().unwrap().len(), 2);

    // 上传损坏文件必须返回 400
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/maintenance/restore-db/upload")
            .header("X-Emby-Token", &token)
            .body(Body::from(b"not a sqlite file".to_vec()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 从历史备份还原
    let (st, _, restored) = send_json(
        &app,
        Request::post("/api/admin/maintenance/restore-db")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": bak_name }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(restored["pre_restore_backup"].as_str().unwrap().starts_with("pre-restore-"));
    assert_eq!(db.list_libraries().unwrap().len(), 1, "还原后应回到备份时的 1 个媒体库");
}

#[tokio::test]
async fn tmdb_episode_groups_absolute_mapping_works() {
    let mock = Router::new()
        .route(
            "/3/tv/{id}/episode_groups",
            get(|AxumPath(_id): AxumPath<String>| async {
                Json(json!({
                    "results": [
                        {
                            "id": "eg-abs-1",
                            "name": "绝对集号顺序",
                            "description": "Anime absolute",
                            "type": 2,
                            "episode_count": 3,
                            "group_count": 1
                        }
                    ]
                }))
            }),
        )
        .route(
            "/3/tv/episode_group/{gid}",
            get(|AxumPath(_gid): AxumPath<String>| async {
                Json(json!({
                    "id": "eg-abs-1",
                    "name": "绝对集号顺序",
                    "type": 2,
                    "groups": [
                        {
                            "name": "All",
                            "order": 1,
                            "episodes": [
                                { "episode_number": 1, "order": 0, "name": "出发", "overview": "第1集简介" },
                                { "episode_number": 2, "order": 1, "name": "遭遇", "overview": "第2集简介" },
                                { "episode_number": 3, "order": 2, "name": "觉醒", "overview": "第3集简介" }
                            ]
                        }
                    ]
                }))
            }),
        )
        .route(
            "/3/tv/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                Json(json!({
                    "id": id.parse::<i64>().unwrap_or(555),
                    "name": "测试番剧",
                    "original_name": "Test Anime",
                    "first_air_date": "2024-01-01",
                    "overview": "测试剧集简介",
                    "genres": [],
                    "networks": []
                }))
            }),
        )
        .route(
            "/3/tv/{id}/images",
            get(|| async { Json(json!({ "posters": [], "backdrops": [] })) }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let tv_dir = tmp.path().join("anime");
    let show_dir = tv_dir.join("TestAnime {tmdb-555}");
    fs::create_dir_all(&show_dir).unwrap();
    fs::write(show_dir.join("TestAnime.S01E03.mkv"), b"EP3_BYTES").unwrap();

    let paths = AppPaths::from_data_dir(data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let mut s = db.get_settings().unwrap_or_default();
    s.plex_metadata_enabled = false;
    s.enable_public_fallback = false;
    s.tmdb_api_key = "test-key".to_string();
    s.tmdb_api_base = format!("http://{addr}/3");
    db.save_settings(&s).unwrap();

    let cfg = paths.load_or_create_config().unwrap();
    let app = build_app(AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db.clone()));

    let (_, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    let token = login["token"].as_str().unwrap().to_string();

    // 查询可用分组 API
    let (st, _, groups) = send_json(
        &app,
        Request::get("/api/admin/tmdb/tv/555/episode-groups")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(groups[0]["id"], "eg-abs-1");

    // 创建启用 tmdbAbsolute 排序的媒体库并扫描
    let (_, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "番剧",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "agent": "tmdb",
                    "agent_prefs": { "show_ordering": "tmdbAbsolute" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    let lib_id = lib["id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let items = db.list_items_in_library(&lib_id).unwrap();
    let ep3 = items.iter().find(|i| i.item_type == "Episode").unwrap();
    assert_eq!(ep3.title, "觉醒");
    assert_eq!(ep3.overview.as_deref(), Some("第3集简介"));
}
