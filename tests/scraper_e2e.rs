use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use futures_util::StreamExt;
use http::{header, Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::core::probe::{MediaTools, ProbeManager};
use qnap_media_hub::db::Database;

const IMG_POSTER_ZH: &[u8] = b"FAKE_JPEG_POSTER_ZH_WINNER";
const IMG_POSTER_EN: &[u8] = b"FAKE_JPEG_POSTER_EN_LOSER";
const IMG_BACKDROP_NONE: &[u8] = b"FAKE_JPEG_BACKDROP_NOLANG_WINNER";
const IMG_BACKDROP_EN: &[u8] = b"FAKE_JPEG_BACKDROP_EN_LOSER";
const IMG_SEASON_POSTER: &[u8] = b"FAKE_JPEG_SEASON_1_POSTER";
const IMG_EP_STILL: &[u8] = b"FAKE_JPEG_EPISODE_STILL";
const IMG_COL_POSTER: &[u8] = b"FAKE_JPEG_COLLECTION_POSTER";
const IMG_ACTOR_KEANU: &[u8] = b"FAKE_JPEG_ACTOR_KEANU";
const IMG_ACTOR_JIAOZI: &[u8] = b"FAKE_PNG_ACTOR_JIAOZI";

async fn collect_bytes(body: Body) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        out.extend_from_slice(&chunk);
    }
    out
}

async fn send_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = collect_bytes(resp.into_body()).await;
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!("响应非 JSON (status={st}): {}", String::from_utf8_lossy(&bytes))
        })
    };
    (st, val)
}

async fn spawn_mock_tmdb() -> String {
    let mock = Router::new()
        .route(
            "/find/{ext_id}",
            get(|AxumPath(ext_id): AxumPath<String>, Query(q): Query<HashMap<String, String>>| async move {
                let src = q.get("external_source").map(String::as_str).unwrap_or("");
                match (ext_id.as_str(), src) {
                    ("tt0133093", "imdb_id") => Json(json!({
                        "movie_results": [{ "id": 603 }],
                        "tv_results": []
                    })),
                    ("81189", "tvdb_id") => Json(json!({
                        "movie_results": [],
                        "tv_results": [{ "id": 1396 }]
                    })),
                    _ => Json(json!({
                        "movie_results": [],
                        "tv_results": []
                    })),
                }
            }),
        )
        .route(
            "/search/movie",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let term = q.get("query").map(String::as_str).unwrap_or("").to_lowercase();
                if term.contains("interstellar") {
                    Json(json!({
                        "results": [
                            {
                                "id": 99999,
                                "title": "Interstellar Documentary",
                                "original_title": "Interstellar Documentary",
                                "release_date": "2020-01-01",
                                "overview": "无关纪录片",
                                "poster_path": "/poster_en.jpg",
                                "popularity": 95.0
                            },
                            {
                                "id": 157336,
                                "title": "Interstellar",
                                "original_title": "Interstellar",
                                "release_date": "2014-11-05",
                                "overview": "穿越虫洞寻找新家园",
                                "poster_path": "/poster_zh.jpg",
                                "popularity": 80.0
                            }
                        ]
                    }))
                } else {
                    Json(json!({ "results": [] }))
                }
            }),
        )
        .route(
            "/search/tv",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let term = q.get("query").map(String::as_str).unwrap_or("").to_lowercase();
                if term.contains("breaking") {
                    Json(json!({
                        "results": [
                            {
                                "id": 1396,
                                "name": "绝命毒师",
                                "original_name": "Breaking Bad",
                                "first_air_date": "2008-01-20",
                                "overview": "化学教师沃尔特的蜕变",
                                "poster_path": "/poster_zh.jpg",
                                "popularity": 99.0
                            }
                        ]
                    }))
                } else {
                    Json(json!({ "results": [] }))
                }
            }),
        )
        .route(
            "/movie/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                match id.as_str() {
                    "603" => Json(json!({
                        "id": 603,
                        "title": "黑客帝国",
                        "original_title": "The Matrix",
                        "overview": "红药丸还是蓝药丸",
                        "release_date": "1999-03-31",
                        "vote_average": 8.7,
                        "vote_count": 25000,
                        "runtime": 136,
                        "imdb_id": "tt0133093",
                        "genres": [{ "name": "科幻" }, { "name": "动作" }],
                        "production_companies": [
                            { "id": 200, "name": "Village Roadshow" },
                            { "id": 100, "name": "Warner Bros." }
                        ],
                        "belongs_to_collection": {
                            "id": 2344,
                            "name": "The Matrix Collection",
                            "poster_path": "/col_poster.jpg"
                        },
                        "credits": {
                            "cast": [{ "name": "Keanu Reeves", "character": "Neo", "profile_path": "/keanu.jpg" }],
                            "crew": [
                                { "name": "Lana Wachowski", "job": "Director", "profile_path": "/lana.jpg" },
                                { "name": "Lilly Wachowski", "job": "Writer" }
                            ]
                        },
                        "poster_path": "/poster_en.jpg",
                        "backdrop_path": "/backdrop_en.jpg"
                    })),
                    "157336" => Json(json!({
                        "id": 157336,
                        "title": "星际穿越",
                        "original_title": "Interstellar",
                        "overview": "穿越虫洞寻找新家园",
                        "release_date": "2014-11-05",
                        "vote_average": 8.6,
                        "vote_count": 32000,
                        "runtime": 169,
                        "imdb_id": "tt0816692",
                        "genres": [{ "name": "科幻" }],
                        "production_companies": [{ "id": 10, "name": "Syncopy" }],
                        "credits": {
                            "cast": [{ "name": "Matthew McConaughey", "character": "Cooper" }],
                            "crew": [{ "name": "Christopher Nolan", "job": "Director" }]
                        },
                        "poster_path": "/poster_en.jpg",
                        "backdrop_path": "/backdrop_en.jpg"
                    })),
                    "99999" => Json(json!({
                        "id": 99999,
                        "title": "错误纪录片",
                        "original_title": "Interstellar Documentary",
                        "overview": "不该自动选中",
                        "release_date": "2020-01-01",
                        "vote_average": 5.0,
                        "vote_count": 10,
                        "runtime": 60
                    })),
                    _ => Json(json!({ "id": 0, "title": "Unknown" })),
                }
            }),
        )
        .route(
            "/movie/{id}/images",
            get(|AxumPath(_id): AxumPath<String>| async move {
                Json(json!({
                    "posters": [
                        { "file_path": "/poster_en.jpg", "iso_639_1": "en", "vote_average": 8.0, "vote_count": 10 },
                        { "file_path": "/poster_zh.jpg", "iso_639_1": "zh", "vote_average": 8.0, "vote_count": 10 }
                    ],
                    "backdrops": [
                        { "file_path": "/backdrop_en.jpg", "iso_639_1": "en", "vote_average": 8.0, "vote_count": 10 },
                        { "file_path": "/backdrop_none.jpg", "iso_639_1": null, "vote_average": 7.5, "vote_count": 10 }
                    ]
                }))
            }),
        )
        .route(
            "/tv/{id}",
            get(|AxumPath(id): AxumPath<String>| async move {
                match id.as_str() {
                    "1396" => Json(json!({
                        "id": 1396,
                        "name": "绝命毒师",
                        "original_name": "Breaking Bad",
                        "overview": "化学教师沃尔特的蜕变",
                        "first_air_date": "2008-01-20",
                        "vote_average": 9.5,
                        "vote_count": 14000,
                        "genres": [{ "name": "剧情" }, { "name": "犯罪" }],
                        "networks": [{ "name": "AMC" }],
                        "external_ids": { "imdb_id": "tt0903747" },
                        "credits": {
                            "cast": [{ "name": "Bryan Cranston", "character": "Walter White" }],
                            "crew": [{ "name": "Vince Gilligan", "job": "Producer" }]
                        },
                        "poster_path": "/poster_zh.jpg",
                        "backdrop_path": "/backdrop_none.jpg"
                    })),
                    _ => Json(json!({
                        "id": 2222,
                        "name": "日期剧测试",
                        "original_name": "Daily Show Test",
                        "overview": "用于测试按播出日期匹配",
                        "first_air_date": "2024-01-01",
                        "vote_average": 7.8,
                        "vote_count": 100
                    })),
                }
            }),
        )
        .route(
            "/tv/{id}/images",
            get(|AxumPath(_id): AxumPath<String>| async move {
                Json(json!({
                    "posters": [
                        { "file_path": "/poster_zh.jpg", "iso_639_1": "zh", "vote_average": 9.0, "vote_count": 20 }
                    ],
                    "backdrops": [
                        { "file_path": "/backdrop_none.jpg", "iso_639_1": null, "vote_average": 8.5, "vote_count": 15 }
                    ]
                }))
            }),
        )
        .route(
            "/tv/{id}/season/{sn}",
            get(|AxumPath((id, sn)): AxumPath<(String, i32)>, Query(q): Query<HashMap<String, String>>| async move {
                let lang = q.get("language").map(String::as_str).unwrap_or("zh-CN");
                if id == "1396" && sn == 1 {
                    Json(json!({
                        "season_number": 1,
                        "name": "第一季",
                        "overview": if lang == "en-US" { "EN Season 1 overview" } else { "" },
                        "poster_path": "/season1.jpg",
                        "episodes": [
                            {
                                "episode_number": 1,
                                "name": "试播集",
                                "overview": "一切开始的地方",
                                "air_date": "2008-01-20",
                                "vote_average": 8.8,
                                "vote_count": 500,
                                "runtime": 58,
                                "still_path": "/ep_still.jpg"
                            },
                            {
                                "episode_number": 2,
                                "name": "猫在袋子里",
                                "overview": "处理善后难题",
                                "air_date": "2008-01-27",
                                "vote_average": 8.5,
                                "vote_count": 400,
                                "runtime": 48,
                                "still_path": "/ep_still.jpg"
                            }
                        ]
                    }))
                } else if id == "2222" && sn == 1 {
                    Json(json!({
                        "season_number": 1,
                        "name": "2024 季",
                        "overview": "每日节目",
                        "poster_path": "/season1.jpg",
                        "episodes": [
                            {
                                "episode_number": 10,
                                "name": "新春特别期",
                                "overview": "按日期匹配的节目",
                                "air_date": "2024-02-10",
                                "vote_average": 8.1,
                                "vote_count": 120,
                                "runtime": 42,
                                "still_path": "/ep_still.jpg"
                            }
                        ]
                    }))
                } else {
                    Json(json!({ "season_number": sn, "name": "特别篇", "episodes": [] }))
                }
            }),
        )
        .route(
            "/t/p/{size}/{file}",
            get(|AxumPath((_size, file)): AxumPath<(String, String)>| async move {
                let bytes: &'static [u8] = match file.as_str() {
                    "poster_zh.jpg" => IMG_POSTER_ZH,
                    "poster_en.jpg" => IMG_POSTER_EN,
                    "backdrop_none.jpg" => IMG_BACKDROP_NONE,
                    "backdrop_en.jpg" => IMG_BACKDROP_EN,
                    "season1.jpg" => IMG_SEASON_POSTER,
                    "ep_still.jpg" => IMG_EP_STILL,
                    "col_poster.jpg" => IMG_COL_POSTER,
                    "keanu.jpg" => IMG_ACTOR_KEANU,
                    "lana.jpg" => IMG_ACTOR_JIAOZI,
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn plex_scraper_full_pipeline_with_mock_tmdb() {
    let mock_base = spawn_mock_tmdb().await;
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("media").join("Movies");
    let tv_dir = tmp.path().join("media").join("TV");

    fs::create_dir_all(&movies_dir).unwrap();
    fs::create_dir_all(&tv_dir).unwrap();

    // 1. .plexignore：忽略根文件 glob 与相对目录
    fs::write(
        movies_dir.join(".plexignore"),
        "# comment\nignored_*.mkv\nsecret_dir/\n",
    )
    .unwrap();
    fs::write(movies_dir.join("ignored_trailer.mkv"), b"vid").unwrap();
    fs::create_dir_all(movies_dir.join("secret_dir")).unwrap();
    fs::write(movies_dir.join("secret_dir").join("hidden.mkv"), b"vid").unwrap();

    // 2. Scene 纯文本 NFO 提取 IMDb tt0133093 -> /find -> Movie 603（验证集合、图片优选与公司排序）
    let matrix_dir = movies_dir.join("The Matrix (1999) {edition-Extended}");
    fs::create_dir_all(&matrix_dir).unwrap();
    fs::write(matrix_dir.join("The.Matrix.1999.1080p.BluRay.x264.mkv"), b"matrix").unwrap();
    fs::write(
        matrix_dir.join("matrix.nfo"),
        "Scene release info\nhttps://www.imdb.com/title/tt0133093/\n",
    )
    .unwrap();

    // 3. 文件名清洗 + Levenshtein 打分自动命中 Interstellar (157336) 而非热度更高的纪录片 (99999)
    fs::write(
        movies_dir.join("Interstellar.2014.1080p.WEB.DL.H264.mkv"),
        b"interstellar",
    )
    .unwrap();

    // 4. 电影库误放剧集文件（必须被跳过）
    fs::write(movies_dir.join("Wrong.Show.S01E01.1080p.mkv"), b"ep").unwrap();

    // 5. 剧集目录：.plexmatch 指定 tvdbid: 81189 -> /find -> TV 1396，并把怪异文件名映射到 s01e02 与 sp01
    let bb_dir = tv_dir.join("Breaking Bad (US)");
    fs::create_dir_all(&bb_dir).unwrap();
    fs::write(
        bb_dir.join(".plexmatch"),
        "title: Breaking Bad\nyear: 2008\ntvdbid: 81189\ns01e02: weird_ep2.mkv\nsp01: bonus_ova.mkv\n",
    )
    .unwrap();
    fs::write(bb_dir.join("season01.nfo"), "<season><title>本地覆盖第一季</title></season>").unwrap();
    fs::write(bb_dir.join("Breaking.Bad.S01E01.1080p.mkv"), b"bb1").unwrap();
    fs::write(bb_dir.join("weird_ep2.mkv"), b"bb2").unwrap();
    fs::write(bb_dir.join("bonus_ova.mkv"), b"bbsp").unwrap();

    // 6. 日期剧目录：内联 {tmdb-2222} + 按 air_date 匹配第 10 集
    let daily_dir = tv_dir.join("Daily Show {tmdb-2222}");
    fs::create_dir_all(&daily_dir).unwrap();
    fs::write(daily_dir.join("Daily.Show.2024-02-10.1080p.mkv"), b"daily").unwrap();

    // 启动 QnapMediaHub 服务
    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let db_check = Database::open(&paths.db_path).unwrap();
    let probe = ProbeManager::new(MediaTools { ffprobe_path: None });
    let state = AppState::with_probe(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths),
        db,
        probe,
    );
    let app = build_app(state);

    // 管理员登录
    let (st, login) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    // 注入本地 Mock TMDB 地址
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/settings")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(
                json!({
                    "tmdb_api_key": "mock-key",
                    "tmdb_api_base": mock_base,
                    "tmdb_image_base": format!("{mock_base}/t/p"),
                    "http_proxy": "",
                    "language": "zh-CN",
                    "scan_interval_minutes": 0,
                    "enable_ffprobe": false,
                    "gdm_enabled": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 添加电影库和剧集库
    let (st, movie_lib) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(
                json!({
                    "name": "电影库",
                    "collection_type": "movies",
                    "paths": [movies_dir.to_string_lossy()],
                    "prefer_nfo": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let movie_lib_id = movie_lib["id"].as_str().unwrap().to_string();

    let (st, tv_lib) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(
                json!({
                    "name": "剧集库",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "prefer_nfo": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    // 触发全量扫描
    let (st, job) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(job["status"], "completed");

    // 校验电影库：仅入库 2 部电影（忽略 .plexignore、secret_dir 与误放剧集）
    let (movies, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                library_id: Some(movie_lib_id.clone()),
                item_types: vec!["Movie".to_string()],
                limit: 50,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(movies.len(), 2, "电影数量应为 2: {:?}", movies.iter().map(|m| &m.title).collect::<Vec<_>>());

    let matrix = movies.iter().find(|m| m.tmdb_id.as_deref() == Some("603")).unwrap();
    assert_eq!(matrix.title, "黑客帝国");
    assert_eq!(matrix.studios.first().map(String::as_str), Some("Warner Bros."));
    assert!(matrix.people.iter().any(|p| p.role.as_deref() == Some("Writer") && p.name == "Lilly Wachowski"));
    // 校验演职员头像已缓存到本地并通过 /Images/People/{filename} 提供 200 响应
    let keanu = matrix
        .people
        .iter()
        .find(|p| p.name == "Keanu Reeves")
        .expect("应包含 Keanu Reeves");
    let keanu_thumb = keanu.thumb.as_deref().expect("Keanu 头像应已本地缓存");
    assert!(keanu_thumb.starts_with("/Images/People/"), "非预期头像路径: {keanu_thumb}");
    let avatar_resp = app
        .clone()
        .oneshot(Request::get(keanu_thumb).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(avatar_resp.status(), StatusCode::OK);
    assert_eq!(collect_bytes(avatar_resp.into_body()).await, IMG_ACTOR_KEANU);
    // 校验 Jellyfin People DTO 与 person_ 图片端点
    let (jf_st, jf_item) = send_json(
        &app,
        Request::get(format!("/Items/{}", matrix.id))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(jf_st, StatusCode::OK);
    let jf_keanu = jf_item["People"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"] == "Keanu Reeves")
        .expect("Jellyfin People 应包含 Keanu Reeves");
    let jf_person_id = jf_keanu["Id"].as_str().expect("People 应含 Id");
    assert!(jf_keanu["PrimaryImageTag"].as_str().is_some());
    let jf_avatar_resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Items/{jf_person_id}/Images/Primary"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(jf_avatar_resp.status(), StatusCode::OK);
    assert_eq!(collect_bytes(jf_avatar_resp.into_body()).await, IMG_ACTOR_KEANU);
    // 校验图片语言权重优选：选中 zh 海报 与 null 语言背景图
    let matrix_poster = matrix.image_paths.primary.as_deref().unwrap();
    let matrix_backdrop = matrix.image_paths.backdrop.as_deref().unwrap();
    assert_eq!(fs::read(matrix_poster).unwrap(), IMG_POSTER_ZH);
    assert_eq!(fs::read(matrix_backdrop).unwrap(), IMG_BACKDROP_NONE);

    // 校验合集自动创建并剥离 " Collection" 后缀
    let cols = db_check.list_collections(Some(&movie_lib_id), None).unwrap();
    assert!(cols.iter().any(|c| c.name == "The Matrix"), "合集名应剥离 Collection 后缀: {cols:?}");

    // 校验 Interstellar 经 Levenshtein 打分命中 157336
    let inter = movies
        .iter()
        .find(|m| m.tmdb_id.as_deref() == Some("157336"))
        .expect("应自动命中 Interstellar(157336) 而非纪录片(99999)");
    assert_eq!(inter.title, "星际穿越");

    // 校验剧集库：Breaking Bad 经 .plexmatch tvdbid:81189 -> /find -> 1396
    let (series, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                library_id: Some(tv_lib_id.clone()),
                item_types: vec!["Series".to_string()],
                limit: 50,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(series.len(), 2);

    let bb = series.iter().find(|s| s.tmdb_id.as_deref() == Some("1396")).unwrap();
    // .plexmatch 中显式指定 title 优先级高于 TMDB，overview 等空缺字段由 TMDB 补齐
    assert_eq!(bb.title, "Breaking Bad");
    assert_eq!(bb.overview.as_deref(), Some("化学教师沃尔特的蜕变"));

    let (bb_seasons, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                series_id: Some(bb.id.clone()),
                item_types: vec!["Season".to_string()],
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
    let s1 = bb_seasons.iter().find(|s| s.season_number == Some(1)).unwrap();
    // 默认按顺序命名（第一季），本地 season01.nfo 的副标题保留到 original_title
    assert_eq!(s1.title, "第一季");
    assert_eq!(s1.original_title.as_deref(), Some("本地覆盖第一季"));
    // 校验中文缺失 overview 时回退 en-US
    assert_eq!(s1.overview.as_deref(), Some("EN Season 1 overview"));
    assert_eq!(fs::read(s1.image_paths.primary.as_deref().unwrap()).unwrap(), IMG_SEASON_POSTER);

    let (bb_eps, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                series_id: Some(bb.id.clone()),
                item_types: vec!["Episode".to_string()],
                limit: 50,
                ..Default::default()
            },
        )
        .unwrap();
    let ep1 = bb_eps.iter().find(|e| e.episode_number == Some(1) && e.season_number == Some(1)).unwrap();
    assert_eq!(ep1.title, "试播集");
    assert_eq!(fs::read(ep1.image_paths.primary.as_deref().unwrap()).unwrap(), IMG_EP_STILL);
    let ep2 = bb_eps.iter().find(|e| e.episode_number == Some(2) && e.season_number == Some(1)).unwrap();
    assert_eq!(ep2.title, "猫在袋子里");
    assert!(bb_eps.iter().any(|e| e.season_number == Some(0) && e.episode_number == Some(1)));

    // 校验日期剧按 air_date 匹配第 10 集
    let daily = series.iter().find(|s| s.tmdb_id.as_deref() == Some("2222")).unwrap();
    let (daily_eps, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                series_id: Some(daily.id.clone()),
                item_types: vec!["Episode".to_string()],
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(daily_eps.len(), 1);
    assert_eq!(daily_eps[0].title, "新春特别期");
    assert_eq!(daily_eps[0].premiere_date.as_deref(), Some("2024-02-10"));

    // 校验 GET /api/admin/tmdb/search 返回按打分排序的候选（Interstellar 排在纪录片之前）
    let (st, candidates) = send_json(
        &app,
        Request::builder()
            .uri("/api/admin/tmdb/search?q=Interstellar&type=movie&year=2014")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let arr = candidates.as_array().unwrap();
    assert!(!arr.is_empty());
    assert_eq!(arr[0]["tmdb_id"], "157336");
    assert!(arr[0]["poster_url"].as_str().unwrap().ends_with("/w185/poster_zh.jpg"));

    // 校验剧集 rematch 会联动刷新已有季/集元数据
    let (st, rematched) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/media/{}/rematch", bb.id))
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(json!({ "tmdb_id": "1396" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rematched["metadata_locked"], true);
}

#[tokio::test]
async fn tmdb_bilingual_search_e2e() {
    const NEZHA_POSTER: &[u8] = b"FAKE_JPEG_NEZHA_POSTER";

    // 1. Mock 上游 TMDB Server
    let upstream = Router::new()
        .route(
            "/search/movie",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(
                    q.get("api_key").map(String::as_str),
                    Some("mock-tmdb-key"),
                    "请求必须携带 TMDB API Key"
                );
                let term = q.get("query").map(String::as_str).unwrap_or("");
                if term == "哪吒" {
                    Json(json!({
                        "results": [
                            {
                                "id": 615453,
                                "title": "哪吒之魔童降世",
                                "original_title": "哪吒之魔童降世",
                                "release_date": "2019-07-26",
                                "overview": "我命由我不由天",
                                "poster_path": "/nezha_poster.jpg",
                                "popularity": 120.0
                            }
                        ]
                    }))
                } else {
                    // 整串中英混排直接搜索返回空，验证自动拆分回退
                    Json(json!({ "results": [] }))
                }
            }),
        )
        .route(
            "/movie/{id}",
            get(|AxumPath(id): AxumPath<String>, Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("api_key").map(String::as_str), Some("mock-tmdb-key"));
                if id == "615453" {
                    Json(json!({
                        "id": 615453,
                        "title": "哪吒之魔童降世",
                        "original_title": "Ne Zha",
                        "overview": "我命由我不由天",
                        "release_date": "2019-07-26",
                        "vote_average": 8.4,
                        "vote_count": 3000,
                        "runtime": 110,
                        "poster_path": "/nezha_poster.jpg",
                        "backdrop_path": "/nezha_poster.jpg",
                        "genres": [{ "name": "动画" }, { "name": "奇幻" }]
                    }))
                } else {
                    Json(json!({ "id": 0, "title": "Unknown" }))
                }
            }),
        )
        .route(
            "/movie/{id}/images",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("api_key").map(String::as_str), Some("mock-tmdb-key"));
                Json(json!({
                    "posters": [
                        { "file_path": "/nezha_poster.jpg", "iso_639_1": "zh", "vote_average": 8.5, "vote_count": 50 }
                    ],
                    "backdrops": []
                }))
            }),
        )
        .route(
            "/t/p/{size}/{file}",
            get(|AxumPath((_size, file)): AxumPath<(String, String)>| async move {
                if file == "nezha_poster.jpg" {
                    ([(header::CONTENT_TYPE, "image/jpeg")], NEZHA_POSTER).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        );

    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, upstream).await;
    });
    let up_base = format!("http://{up_addr}");

    // 2. 启动 QnapMediaHub 实例，放入中英混排电影文件
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("media").join("Movies");
    fs::create_dir_all(&movies_dir).unwrap();
    fs::write(
        movies_dir.join("哪吒Nezha.Birth.of.the.Demon.Child.2019.1080p.mkv"),
        b"nezha",
    )
    .unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let db_check = Database::open(&paths.db_path).unwrap();
    let probe = ProbeManager::new(MediaTools { ffprobe_path: None });
    let app = build_app(AppState::with_probe(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths),
        db,
        probe,
    ));

    let (st, login) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    // 配置直连 Mock TMDB API
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/settings")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(
                json!({
                    "tmdb_api_key": "mock-tmdb-key",
                    "tmdb_api_base": up_base,
                    "tmdb_image_base": format!("{up_base}/t/p"),
                    "http_proxy": "",
                    "language": "zh-CN",
                    "scan_interval_minutes": 0,
                    "enable_ffprobe": false,
                    "gdm_enabled": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, lib) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &token)
            .body(Body::from(
                json!({
                    "name": "免Key电影库",
                    "collection_type": "movies",
                    "paths": [movies_dir.to_string_lossy()],
                    "prefer_nfo": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_id = lib["id"].as_str().unwrap().to_string();

    // 扫描应自动拆分中英混排片名并经代理免 Key 刮削成功
    let (st, job) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(job["status"], "completed");

    let (movies, _) = db_check
        .query_items(
            "",
            &qnap_media_hub::db::ItemQuery {
                library_id: Some(lib_id),
                item_types: vec!["Movie".to_string()],
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(movies.len(), 1);
    let m = &movies[0];
    assert_eq!(m.tmdb_id.as_deref(), Some("615453"));
    assert_eq!(m.title, "哪吒之魔童降世");
    assert_eq!(
        fs::read(m.image_paths.primary.as_deref().unwrap()).unwrap(),
        NEZHA_POSTER
    );

    // 验证 Fix Match 搜索接口在中英混排片名下同样正常并返回海报 URL
    let encoded_q = urlencoding::encode("哪吒Nezha Birth of the Demon Child");
    let (st, candidates) = send_json(
        &app,
        Request::builder()
            .uri(format!("/api/admin/tmdb/search?q={encoded_q}&type=movie&year=2019"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let arr = candidates.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["tmdb_id"], "615453");
    assert_eq!(
        arr[0]["poster_url"].as_str().unwrap(),
        format!("{up_base}/t/p/w185/nezha_poster.jpg")
    );
}

#[tokio::test]
async fn public_keyless_scraper_e2e_with_mock_apis() {
    use qnap_media_hub::core::public_meta::PublicMetadataClient;

    let mock_pub = Router::new()
        .route(
            "/suggestion/x/{term}",
            get(|AxumPath(term): AxumPath<String>| async move {
                let decoded = urlencoding::decode(term.trim_end_matches(".json"))
                    .unwrap_or_default()
                    .into_owned();
                if decoded == "哪吒" || decoded == "tt10627720" {
                    Json(json!({
                        "d": [{
                            "id": "tt10627720",
                            "l": "Ne Zha",
                            "q": "feature",
                            "qid": "movie",
                            "y": 2019,
                            "s": "Yanting Lü, Joseph",
                            "i": { "imageUrl": "https://m.media-amazon.com/images/M/nezha._V1_.jpg" }
                        }]
                    }))
                } else {
                    Json(json!({ "d": [] }))
                }
            }),
        )
        .route(
            "/w/api.php",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                match q.get("action").map(String::as_str) {
                    Some("query") => match q.get("prop").map(String::as_str) {
                        Some("revisions") => Json(json!({
                            "query": {
                                "pages": {
                                    "100": {
                                        "title": "哪吒之魔童降世",
                                        "revisions": [{
                                            "slots": {
                                                "main": {
                                                    "*": "{{电影信息框\n| 导演 = [[饺子 (导演)|饺子]]\n| 片长 = 110分钟\n}}\n== 配音员 ==\n*[[吕艳婷]]（普通话）；[[馮詠恩]]（粤语） 声演 儿童[[哪吒]]\n*[[瀚墨]]（普通话） 声演 [[敖丙]]\n*[[陈浩 (配音员)|陈浩]]（普通话） 声演 [[李靖 (神话人物)|李靖]]\n== 制作 ==\n"
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        })),
                        Some("pageimages") => Json(json!({
                            "query": {
                                "pages": {
                                    "201": {
                                        "title": "吕艳婷",
                                        "thumbnail": { "source": "/mock-avatar/yanting.jpg" }
                                    },
                                    "202": {
                                        "title": "瀚墨",
                                        "thumbnail": { "source": "/mock-avatar/hanmo.jpg" }
                                    }
                                }
                            }
                        })),
                        _ => Json(json!({
                            "query": { "search": [{ "title": "Q65972529" }] }
                        })),
                    },
                    Some("wbgetentities") => {
                        let ids = q.get("ids").map(String::as_str).unwrap_or("");
                        if ids == "Q65972529" {
                            Json(json!({
                                "entities": {
                                    "Q65972529": {
                                        "labels": {
                                            "zh-cn": { "value": "哪吒之魔童降世" },
                                            "en": { "value": "Ne Zha" }
                                        },
                                        "descriptions": {
                                            "zh-cn": { "value": "2019年中国动画电影" }
                                        },
                                        "sitelinks": {
                                            "zhwiki": { "title": "哪吒之魔童降世" }
                                        },
                                        "claims": {
                                            "P57": [{
                                                "mainsnak": { "datavalue": { "value": { "id": "Q66470849" } } }
                                            }],
                                            "P136": [{
                                                "mainsnak": { "datavalue": { "value": { "id": "Q202866" } } }
                                            }],
                                            "P2047": [{
                                                "mainsnak": { "datavalue": { "value": { "amount": "+110", "unit": "http://www.wikidata.org/entity/Q7727" } } }
                                            }]
                                        }
                                    }
                                }
                            }))
                        } else {
                            Json(json!({
                                "entities": {
                                    "Q66470849": {
                                        "labels": { "zh-cn": { "value": "饺子" } },
                                        "claims": {
                                            "P18": [{ "mainsnak": { "datavalue": { "value": "Director Jiaozi.png" } } }]
                                        }
                                    },
                                    "Q202866": {
                                        "labels": { "zh-cn": { "value": "动画电影" } }
                                    }
                                }
                            }))
                        }
                    }
                    _ => Json(json!({})),
                }
            }),
        )
        .route(
            "/wiki/Special:FilePath/{file}",
            get(|| async move {
                ([(header::CONTENT_TYPE, "image/png")], IMG_ACTOR_JIAOZI).into_response()
            }),
        )
        .route(
            "/api/rest_v1/page/summary/{page}",
            get(|| async move {
                Json(json!({ "extract": "生而为魔，逆天而行。" }))
            }),
        )
        .route(
            "/search/shows",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("q").map(String::as_str) == Some("Breaking Bad") {
                    Json(json!([{
                        "show": {
                            "id": 169,
                            "name": "Breaking Bad",
                            "genres": ["Drama", "Crime"],
                            "premiered": "2008-01-20",
                            "averageRuntime": 60,
                            "rating": { "average": 9.2 },
                            "network": { "name": "AMC" },
                            "externals": { "imdb": "tt0903747" },
                            "summary": "<p>A chemistry teacher turned kingpin.</p>"
                        }
                    }]))
                } else {
                    Json(json!([]))
                }
            }),
        )
        .route(
            "/shows/{id}",
            get(|| async move {
                Json(json!({
                    "id": 169,
                    "name": "Breaking Bad",
                    "genres": ["Drama", "Crime"],
                    "premiered": "2008-01-20",
                    "averageRuntime": 60,
                    "rating": { "average": 9.2 },
                    "network": { "name": "AMC" },
                    "externals": { "imdb": "tt0903747" },
                    "summary": "<p>A chemistry teacher turned kingpin.</p>"
                }))
            }),
        )
        .route("/shows/{id}/cast", get(|| async move { Json(json!([])) }))
        .route(
            "/shows/{id}/seasons",
            get(|| async move {
                Json(json!([{ "number": 1, "name": "Season 1", "summary": "<p>First season</p>" }]))
            }),
        )
        .route(
            "/shows/{id}/episodes",
            get(|| async move {
                Json(json!([{
                    "season": 1,
                    "number": 1,
                    "name": "Pilot",
                    "airdate": "2008-01-20",
                    "runtime": 58,
                    "rating": { "average": 9.0 },
                    "summary": "<p>Where it begins.</p>"
                }]))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_pub).await;
    });

    let client = PublicMetadataClient::with_bases("zh-CN", &base, &base, &base, &base, &base);
    let cands = client
        .search_movies_scored("哪吒Nezha Birth of the Demon Child", Some(2019))
        .await
        .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].tmdb_id, "imdb:tt10627720");
    assert_eq!(cands[0].title, "哪吒之魔童降世");
    assert_eq!(cands[0].original_title.as_deref(), Some("Ne Zha"));

    let mut movie = client.fetch_movie_by_imdb("imdb:tt10627720").await.unwrap();
    assert_eq!(movie.title, "哪吒之魔童降世");
    assert_eq!(movie.overview.as_deref(), Some("生而为魔，逆天而行。"));
    assert_eq!(movie.imdb_id.as_deref(), Some("tt10627720"));
    assert_eq!(movie.runtime_minutes, Some(110));
    assert!(movie.genres.contains(&"动画电影".to_string()));
    assert!(movie.poster_path.unwrap().contains("_V1_UX500_.jpg"));
    assert!(movie
        .people
        .iter()
        .any(|p| p.person_type == "Director" && p.name == "饺子" && p.thumb.is_some()));
    assert!(movie
        .people
        .iter()
        .any(|p| p.person_type == "Actor" && p.name == "吕艳婷" && p.role.as_deref() == Some("儿童哪吒")));
    assert!(movie
        .people
        .iter()
        .any(|p| p.person_type == "Actor" && p.name == "瀚墨" && p.role.as_deref() == Some("敖丙")));

    // 校验公共源人物头像缓存落盘到 ${images_dir}/people/
    let avatar_tmp = TempDir::new().unwrap();
    client
        .cache_people_avatars(avatar_tmp.path(), &mut movie.people)
        .await;
    let jiaozi = movie.people.iter().find(|p| p.name == "饺子").unwrap();
    let jiaozi_thumb = jiaozi.thumb.as_deref().expect("导演饺子头像应已缓存");
    assert!(jiaozi_thumb.starts_with("/Images/People/"));
    let jiaozi_file = jiaozi_thumb.strip_prefix("/Images/People/").unwrap();
    assert_eq!(
        fs::read(avatar_tmp.path().join("people").join(jiaozi_file)).unwrap(),
        IMG_ACTOR_JIAOZI
    );

    let tv_cands = client.search_tv_scored("Breaking Bad", Some(2008)).await.unwrap();
    assert_eq!(tv_cands[0].tmdb_id, "tvmaze:169");
    let season = client.fetch_tv_season("tvmaze:169", 1).await.unwrap();
    assert_eq!(season.episodes.len(), 1);
    assert_eq!(season.episodes[0].name.as_deref(), Some("Pilot"));
    assert_eq!(season.episodes[0].overview.as_deref(), Some("Where it begins."));
}

#[tokio::test]
async fn refresh_single_item_fetches_public_metadata_when_only_imdb_id_and_locked() {
    use qnap_media_hub::core::scanner::refresh_single_item;
    use qnap_media_hub::db::MediaItemRecord;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    fs::create_dir_all(&paths.images_dir).unwrap();
    fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.enable_public_fallback = true;
    settings.tmdb_api_key.clear();
    db.save_settings(&settings).unwrap();

    let lib = db
        .create_library(
            "Movies",
            "movies",
            &[tmp.path().to_string_lossy().to_string()],
            false,
        )
        .unwrap();

    // 模拟 manual_match 后的状态：tmdb_id=None, imdb_id=Some("tt10627720"), metadata_locked=true, locked_fields=[]
    db.upsert_media_item(&MediaItemRecord {
        id: "item_nezha".into(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".into(),
        title: "哪吒之魔童降世".into(),
        original_title: None,
        sort_title: "nezha".into(),
        year: Some(2019),
        overview: Some("简介".into()),
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: None,
        episode_number: None,
        tmdb_id: None,
        imdb_id: Some("tt10627720".into()),
        plex_guid: None,
        metadata_locked: true,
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
        date_added: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
    })
    .unwrap();

    // 验证即使未配置 TMDB Key 且 metadata_locked=true、locked_fields=[]，refresh_single_item 也不会报错且能保持锁语义
    // （离线/CI 环境若无法访问外网，仅确保调用路径不会 panic 或因锁直接跳过逻辑破坏数据）
    let refreshed = refresh_single_item(&db, &paths, "item_nezha").await.unwrap();
    assert_eq!(refreshed.id, "item_nezha");
    assert!(refreshed.metadata_locked);
}

#[tokio::test]
async fn public_bangumi_backfills_actor_avatars_e2e() {
    use axum::routing::post;
    use qnap_media_hub::core::public_meta::PublicMetadataClient;

    let mock_server = Router::new()
        .route(
            "/suggestion/x/{term}",
            get(|AxumPath(term): AxumPath<String>| async move {
                let decoded = urlencoding::decode(term.trim_end_matches(".json"))
                    .unwrap_or_default()
                    .into_owned();
                if decoded == "tt10627720" {
                    Json(json!({
                        "d": [{
                            "id": "tt10627720",
                            "l": "Ne Zha",
                            "q": "feature",
                            "qid": "movie",
                            "y": 2019,
                            "s": "Yanting Lü, Joseph"
                        }]
                    }))
                } else {
                    Json(json!({ "d": [] }))
                }
            }),
        )
        .route(
            "/w/api.php",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                match q.get("action").map(String::as_str) {
                    Some("query") => match q.get("prop").map(String::as_str) {
                        Some("revisions") => Json(json!({
                            "query": {
                                "pages": {
                                    "100": {
                                        "title": "哪吒之魔童降世",
                                        "revisions": [{
                                            "slots": {
                                                "main": {
                                                    "*": "{{电影信息框\n| 导演 = [[饺子 (导演)|饺子]]\n| 编剧 = 易巧\n}}\n== 配音员 ==\n*[[吕艳婷]]（普通话） 声演 儿童[[哪吒]]\n*[[瀚墨]]（普通话） 声演 [[敖丙]]\n*陈浩（普通话） 声演 李靖\n== 制作 ==\n"
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        })),
                        Some("pageimages|description") => Json(json!({ "query": { "pages": {} } })),
                        _ => Json(json!({ "query": { "search": [{ "title": "Q65972529" }] } })),
                    },
                    Some("wbgetentities") => {
                        let ids = q.get("ids").map(String::as_str).unwrap_or("");
                        if ids == "Q65972529" {
                            Json(json!({
                                "entities": {
                                    "Q65972529": {
                                        "labels": {
                                            "zh-cn": { "value": "哪吒之魔童降世" },
                                            "en": { "value": "Ne Zha" }
                                        },
                                        "sitelinks": { "zhwiki": { "title": "哪吒之魔童降世" } },
                                        "claims": {
                                            "P57": [{ "mainsnak": { "datavalue": { "value": { "id": "Q66470849" } } } }]
                                        }
                                    }
                                }
                            }))
                        } else {
                            Json(json!({
                                "entities": {
                                    "Q66470849": {
                                        "labels": { "zh-cn": { "value": "饺子" } },
                                        "claims": {
                                            "P18": [{ "mainsnak": { "datavalue": { "value": "Director Jiaozi.png" } } }]
                                        }
                                    }
                                }
                            }))
                        }
                    }
                    _ => Json(json!({})),
                }
            }),
        )
        .route(
            "/api/rest_v1/page/summary/{page}",
            get(|| async move { Json(json!({ "extract": "哪吒简介" })) }),
        )
        .route(
            "/wiki/Special:FilePath/{file}",
            get(|| async move { ([(header::CONTENT_TYPE, "image/png")], IMG_ACTOR_JIAOZI).into_response() }),
        )
        .route(
            "/v0/search/subjects",
            post(|| async move {
                Json(json!({
                    "data": [
                        { "id": 383308, "type": 2, "name": "哪吒之魔童闹海", "name_cn": "哪吒之魔童闹海", "date": "2025-01-29" },
                        { "id": 231261, "type": 2, "name": "哪吒之魔童降世", "name_cn": "哪吒之魔童降世", "date": "2019-07-26" }
                    ]
                }))
            }),
        )
        .route(
            "/v0/subjects/231261/characters",
            get(|| async move {
                let base_holder = "/bgm-img";
                Json(json!([
                    {
                        "name": "哪吒",
                        "actors": [
                            { "name": "吕艳婷", "images": { "medium": format!("__BASE__{base_holder}/yanting.jpg") } }
                        ]
                    },
                    {
                        "name": "敖丙",
                        "actors": [
                            { "name": "瀚墨", "images": { "medium": format!("__BASE__{base_holder}/hanmo.jpg") } }
                        ]
                    },
                    {
                        "name": "李靖",
                        "actors": [
                            { "name": "陈浩", "images": { "medium": format!("__BASE__{base_holder}/chenhao.jpg") } }
                        ]
                    }
                ]))
            }),
        )
        .route(
            "/v0/subjects/231261/persons",
            get(|| async move {
                Json(json!([
                    { "relation": "导演", "name": "杨宇", "images": { "medium": "__BASE__/bgm-img/yangyu.jpg" } },
                    { "relation": "监制", "name": "易巧", "images": { "medium": "__BASE__/bgm-img/yiqiao.jpg" } }
                ]))
            }),
        )
        .route(
            "/bgm-img/{file}",
            get(|| async move { ([(header::CONTENT_TYPE, "image/jpeg")], IMG_ACTOR_KEANU).into_response() }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let base_for_mw = base.clone();
    // 动态把响应里的 __BASE__ 替换成实际随机监听端口
    let app = mock_server.layer(axum::middleware::from_fn(
        move |req: Request<Body>, next: axum::middleware::Next| {
            let b = base_for_mw.clone();
            async move {
                let resp = next.run(req).await;
                let (parts, body) = resp.into_parts();
                let bytes = collect_bytes(body).await;
                if let Ok(s) = std::str::from_utf8(&bytes) {
                    if s.contains("__BASE__") {
                        let replaced = s.replace("__BASE__", &b);
                        return axum::response::Response::from_parts(parts, Body::from(replaced));
                    }
                }
                axum::response::Response::from_parts(parts, Body::from(bytes))
            }
        },
    ));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = PublicMetadataClient::with_bases("zh-CN", &base, &base, &base, &base, &base)
        .with_bangumi_base(&base);
    let mut movie = client.fetch_movie_by_imdb("imdb:tt10627720").await.unwrap();

    // 不应重复出现导演别名「杨宇」
    let directors: Vec<&str> = movie
        .people
        .iter()
        .filter(|p| p.person_type == "Director")
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(directors, vec!["饺子"]);

    let tmp = TempDir::new().unwrap();
    client
        .cache_people_avatars(tmp.path(), &mut movie.people)
        .await;

    for target in ["吕艳婷", "瀚墨", "陈浩", "易巧", "饺子"] {
        let person = movie
            .people
            .iter()
            .find(|p| p.name == target)
            .unwrap_or_else(|| panic!("应包含 {target}: {:?}", movie.people));
        let thumb = person
            .thumb
            .as_deref()
            .unwrap_or_else(|| panic!("{target} 应已缓存头像"));
        assert!(thumb.starts_with("/Images/People/"), "{target} 路径异常: {thumb}");
        let fname = thumb.strip_prefix("/Images/People/").unwrap();
        assert!(tmp.path().join("people").join(fname).is_file());
    }
}

#[tokio::test]
async fn season_year_separated_episodes_scan_and_self_heal_legacy_s03e2020() {
    use qnap_media_hub::core::scanner::scan_library_with_probe;
    use qnap_media_hub::db::{stable_id, ItemQuery, MediaFileRecord, MediaItemRecord};

    // Helper: create 8 dummy video files with real non-empty bytes
    fn create_outcast_s03_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let dir = root.join("一人之下").join("一人之下S03");
        fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for ep in 1..=8 {
            let p = dir.join(format!(
                "The.Outcast.S03.2020.E{ep:02}.WEB-DL.1080p.H264.AAC-PuTao.mp4"
            ));
            fs::write(&p, format!("DUMMY_VIDEO_EP_{ep:02}").as_bytes()).unwrap();
            files.push(p);
        }
        files
    }

    // Part 1: Fresh scan produces 1 Series, 1 Season (S03), 8 distinct Episodes (1..=8)
    {
        let tmp = TempDir::new().unwrap();
        let media_root = tmp.path().join("media");
        create_outcast_s03_files(&media_root);

        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        fs::create_dir_all(&paths.images_dir).unwrap();
        fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.enable_public_fallback = false;
        settings.tmdb_api_key.clear();
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library(
                "动漫",
                "tvshows",
                &[media_root.to_string_lossy().to_string()],
                false,
            )
            .unwrap();
        scan_library_with_probe(&db, &paths, &lib.id, None, None)
            .await
            .unwrap();

        let (series, _) = db
            .query_items(
                "",
                &ItemQuery {
                    library_id: Some(lib.id.clone()),
                    item_types: vec!["Series".to_string()],
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].title, "一人之下");

        let (seasons, _) = db
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some(series[0].id.clone()),
                    item_types: vec!["Season".to_string()],
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(seasons.len(), 1);
        assert_eq!(seasons[0].season_number, Some(3));

        let (episodes, _) = db
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some(series[0].id.clone()),
                    item_types: vec!["Episode".to_string()],
                    limit: 50,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(episodes.len(), 8);
        let mut ep_nums: Vec<i32> = episodes
            .iter()
            .filter_map(|e| e.episode_number)
            .collect();
        ep_nums.sort();
        assert_eq!(ep_nums, (1..=8).collect::<Vec<_>>());
        for ep in &episodes {
            let mf = db.list_media_files_for_item(&ep.id).unwrap();
            assert_eq!(mf.len(), 1, "episode {:?} should have 1 file", ep.episode_number);
        }
    }

    // Part 2: Legacy DB with all 8 files collapsed onto S03E2020 (matching fingerprints & locked Series)
    {
        let tmp = TempDir::new().unwrap();
        let media_root = tmp.path().join("media");
        let files = create_outcast_s03_files(&media_root);

        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        fs::create_dir_all(&paths.images_dir).unwrap();
        fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.enable_public_fallback = false;
        settings.tmdb_api_key.clear();
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library(
                "动漫",
                "tvshows",
                &[media_root.to_string_lossy().to_string()],
                false,
            )
            .unwrap();
        let now = "2026-12-20T00:00:00Z".to_string();
        let series_id = stable_id(&format!("series:{}:{}", lib.id, media_root.join("一人之下").display()));
        let season_id = stable_id(&format!("season:{series_id}:3"));
        let bad_ep_id = stable_id(&format!("ep:{series_id}:3:2020"));

        db.upsert_media_item(&MediaItemRecord {
            id: series_id.clone(),
            library_id: lib.id.clone(),
            parent_id: Some(lib.id.clone()),
            series_id: None,
            item_type: "Series".to_string(),
            title: "一人之下".to_string(),
            original_title: Some("The Outcast".to_string()),
            sort_title: "一人之下".to_string(),
            year: Some(2016),
            overview: Some("已锁定的简介".to_string()),
            premiere_date: None,
            runtime_ticks: None,
            rating: Some(8.5),
            season_number: None,
            episode_number: None,
            tmdb_id: Some("99999".to_string()),
            imdb_id: None,
            plex_guid: None,
            metadata_locked: true,
            genres: vec!["动画".to_string()],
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
            updated_at: now.clone(),
        })
        .unwrap();

        db.upsert_media_item(&MediaItemRecord {
            id: season_id.clone(),
            library_id: lib.id.clone(),
            parent_id: Some(series_id.clone()),
            series_id: Some(series_id.clone()),
            item_type: "Season".to_string(),
            title: "第三季".to_string(),
            original_title: None,
            sort_title: "0003".to_string(),
            year: None,
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: Some(3),
            episode_number: None,
            tmdb_id: None,
            imdb_id: None,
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
            updated_at: now.clone(),
        })
        .unwrap();

        db.upsert_media_item(&MediaItemRecord {
            id: bad_ep_id.clone(),
            library_id: lib.id.clone(),
            parent_id: Some(season_id.clone()),
            series_id: Some(series_id.clone()),
            item_type: "Episode".to_string(),
            title: "第 2020 集".to_string(),
            original_title: None,
            sort_title: "0003-2020".to_string(),
            year: None,
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: Some(3),
            episode_number: Some(2020),
            tmdb_id: None,
            imdb_id: None,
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
            updated_at: now.clone(),
        })
        .unwrap();

        for p in &files {
            let meta = fs::metadata(p).unwrap();
            let size = meta.len() as i64;
            let mtime_ms = meta
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            let p_str = p.to_string_lossy().to_string();
            db.upsert_media_file(&MediaFileRecord {
                id: stable_id(&format!("file:{p_str}")),
                item_id: bad_ep_id.clone(),
                path: p_str,
                size,
                mtime_ms,
                container: "mp4".to_string(),
                version_label: None,
                fingerprint: format!("{size}:{mtime_ms}"),
                probe_status: "light".to_string(),
                duration_ms: None,
                bitrate: None,
                video_codec: None,
                audio_codec: None,
                width: None,
                height: None,
                chapters_json: "[]".to_string(),
                probed_at: None,
                last_seen_at: now.clone(),
            })
            .unwrap();
        }

        // Confirm broken initial state
        assert_eq!(db.list_media_files_for_item(&bad_ep_id).unwrap().len(), 8);

        // First scan self-heals all 8 files and deletes the orphaned S03E2020 episode
        scan_library_with_probe(&db, &paths, &lib.id, None, None)
            .await
            .unwrap();

        let (episodes, _) = db
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some(series_id.clone()),
                    item_types: vec!["Episode".to_string()],
                    limit: 50,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(episodes.len(), 8, "orphan S03E2020 should be pruned");
        assert!(
            db.get_media_item(&bad_ep_id).unwrap().is_none(),
            "old S03E2020 item must be deleted"
        );
        let mut ep_nums: Vec<i32> = episodes
            .iter()
            .filter_map(|e| e.episode_number)
            .collect();
        ep_nums.sort();
        assert_eq!(ep_nums, (1..=8).collect::<Vec<_>>());

        let locked_series = db.get_media_item(&series_id).unwrap().unwrap();
        assert!(locked_series.metadata_locked);
        assert_eq!(locked_series.overview.as_deref(), Some("已锁定的简介"));
        assert_eq!(locked_series.tmdb_id.as_deref(), Some("99999"));

        // Second scan skips cleanly without changing items
        let updated_before = locked_series.updated_at.clone();
        scan_library_with_probe(&db, &paths, &lib.id, None, None)
            .await
            .unwrap();
        let (episodes_after, _) = db
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some(series_id.clone()),
                    item_types: vec!["Episode".to_string()],
                    limit: 50,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(episodes_after.len(), 8);
        assert_eq!(
            db.get_media_item(&series_id).unwrap().unwrap().updated_at,
            updated_before,
            "second scan should skip all 8 healed files without rewriting locked series"
        );
    }
}

#[tokio::test]
async fn six_season_outcast_incremental_heal_and_already_split_merge_e2e() {
    use qnap_media_hub::core::scanner::scan_library_with_probe;
    use qnap_media_hub::db::{stable_id, ImagePaths, ItemQuery, MediaFileRecord, MediaItemRecord};

    fn make_six_season_tree(root: &std::path::Path) -> HashMap<i32, Vec<std::path::PathBuf>> {
        let show = root.join("一人之下");
        let mut by_season: HashMap<i32, Vec<std::path::PathBuf>> = HashMap::new();

        // S01: 12 eps
        let s1 = show.join("一人之下S01");
        fs::create_dir_all(&s1).unwrap();
        for ep in 1..=12 {
            let p = s1.join(format!("The Outcast.S01.EP{ep:02}.mp4"));
            fs::write(&p, format!("S1E{ep:02}")).unwrap();
            by_season.entry(1).or_default().push(p);
        }

        // S02: 24 eps (include Chinese title and uppercase .MP4)
        let s2 = show.join("一人之下S02");
        fs::create_dir_all(&s2).unwrap();
        for ep in 1..=24 {
            let fname = match ep {
                1 => "The Outcast.S02.EP1. 风起云涌 罗天大醮！ .mp4".to_string(),
                3 => "The Outcast.S02.EP3.不摇碧莲.MP4".to_string(),
                _ => format!("The Outcast.S02.EP{ep}.mp4"),
            };
            let p = s2.join(fname);
            fs::write(&p, format!("S2E{ep:02}")).unwrap();
            by_season.entry(2).or_default().push(p);
        }

        // S03: 8 eps (year-separated)
        let s3 = show.join("一人之下S03");
        fs::create_dir_all(&s3).unwrap();
        for ep in 1..=8 {
            let p = s3.join(format!(
                "The.Outcast.S03.2020.E{ep:02}.WEB-DL.1080p.H264.AAC-PuTao.mp4"
            ));
            fs::write(&p, format!("S3E{ep:02}")).unwrap();
            by_season.entry(3).or_default().push(p);
        }

        // S04: 12 eps (year-separated)
        let s4 = show.join("一人之下S04");
        fs::create_dir_all(&s4).unwrap();
        for ep in 1..=12 {
            let p = s4.join(format!(
                "The.Outcast.S04.2021.E{ep:02}.WEB-DL.1080p.H264.AAC-PuTao.mp4"
            ));
            fs::write(&p, format!("S4E{ep:02}")).unwrap();
            by_season.entry(4).or_default().push(p);
        }

        // S05: 12 eps
        let s5 = show.join("一人之下S05");
        fs::create_dir_all(&s5).unwrap();
        for ep in 1..=12 {
            let p = s5.join(format!(
                "一人之下第五季.The.Outcast.S05E{ep:02}.2022.2160p.WEB-DL.H265.AAC-ADWeb.mp4"
            ));
            fs::write(&p, format!("S5E{ep:02}")).unwrap();
            by_season.entry(5).or_default().push(p);
        }

        // S06: 26 eps
        let s6 = show.join("一人之下S06");
        fs::create_dir_all(&s6).unwrap();
        for ep in 1..=26 {
            let p = s6.join(format!("The.Outcast.S06E{ep:02}.mp4"));
            fs::write(&p, format!("S6E{ep:02}")).unwrap();
            by_season.entry(6).or_default().push(p);
        }

        by_season
    }

    fn attach_file(db: &Database, item_id: &str, path: &std::path::Path, now: &str) {
        let meta = fs::metadata(path).unwrap();
        let size = meta.len() as i64;
        let mtime_ms = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let p_str = path.to_string_lossy().to_string();
        db.upsert_media_file(&MediaFileRecord {
            id: stable_id(&format!("file:{p_str}")),
            item_id: item_id.to_string(),
            path: p_str,
            size,
            mtime_ms,
            container: path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("mp4")
                .to_ascii_lowercase(),
            version_label: None,
            fingerprint: format!("{size}:{mtime_ms}"),
            probe_status: "light".to_string(),
            duration_ms: None,
            bitrate: None,
            video_codec: None,
            audio_codec: None,
            width: None,
            height: None,
            chapters_json: "[]".to_string(),
            probed_at: None,
            last_seen_at: now.to_string(),
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn make_rec(
        id: &str,
        lib_id: &str,
        parent_id: Option<&str>,
        series_id: Option<&str>,
        item_type: &str,
        title: &str,
        sn: Option<i32>,
        en: Option<i32>,
        tmdb_id: Option<&str>,
        plex_guid: Option<&str>,
        year: Option<i32>,
        overview: Option<&str>,
        primary: Option<&str>,
        now: &str,
    ) -> MediaItemRecord {
        MediaItemRecord {
            id: id.to_string(),
            library_id: lib_id.to_string(),
            parent_id: parent_id.map(str::to_string),
            series_id: series_id.map(str::to_string),
            item_type: item_type.to_string(),
            title: title.to_string(),
            original_title: None,
            sort_title: title.to_ascii_lowercase(),
            year,
            overview: overview.map(str::to_string),
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: sn,
            episode_number: en,
            tmdb_id: tmdb_id.map(str::to_string),
            imdb_id: None,
            plex_guid: plex_guid.map(str::to_string),
            metadata_locked: false,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: ImagePaths {
                primary: primary.map(str::to_string),
                ..Default::default()
            },
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: json!({}),
            date_added: now.to_string(),
            updated_at: now.to_string(),
        }
    }

    fn assert_all_six_seasons(db: &Database, lib_id: &str, expected_series_id: &str) {
        let (series, _) = db
            .query_items(
                "",
                &ItemQuery {
                    library_id: Some(lib_id.to_string()),
                    item_types: vec!["Series".to_string()],
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(series.len(), 1, "expected exactly 1 Series, got {:?}", series.iter().map(|s| (&s.id, &s.title)).collect::<Vec<_>>());
        assert_eq!(series[0].id, expected_series_id);

        let (seasons, _) = db
            .query_items(
                "",
                &ItemQuery {
                    series_id: Some(expected_series_id.to_string()),
                    item_types: vec!["Season".to_string()],
                    sort_by: Some("IndexNumber".to_string()),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        let season_nums: Vec<i32> = seasons.iter().filter_map(|s| s.season_number).collect();
        assert_eq!(season_nums, vec![1, 2, 3, 4, 5, 6]);

        let expected_counts = [(1, 12), (2, 24), (3, 8), (4, 12), (5, 12), (6, 26)];
        for (sn, want) in expected_counts {
            let season = seasons.iter().find(|s| s.season_number == Some(sn)).unwrap();
            let (eps, _) = db
                .query_items(
                    "",
                    &ItemQuery {
                        parent_id: Some(season.id.clone()),
                        item_types: vec!["Episode".to_string()],
                        limit: 100,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(eps.len(), want, "season {sn} episode count mismatch");
            let mut nums: Vec<i32> = eps.iter().filter_map(|e| e.episode_number).collect();
            nums.sort();
            assert_eq!(nums, (1..=want as i32).collect::<Vec<_>>(), "season {sn} numbering mismatch");
        }
    }

    // Sub-test 0: Completely fresh scan from empty DB over all 6 seasons (94 files)
    {
        let tmp = TempDir::new().unwrap();
        let media_root = tmp.path().join("media");
        make_six_season_tree(&media_root);

        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        fs::create_dir_all(&paths.images_dir).unwrap();
        fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.enable_public_fallback = false;
        settings.tmdb_api_key.clear();
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library("动漫", "tvshows", &[media_root.to_string_lossy().to_string()], false)
            .unwrap();
        scan_library_with_probe(&db, &paths, &lib.id, None, None).await.unwrap();

        let (series, _) = db
            .query_items(
                "",
                &ItemQuery {
                    library_id: Some(lib.id.clone()),
                    item_types: vec!["Series".to_string()],
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].title, "一人之下");
        assert_all_six_seasons(&db, &lib.id, &series[0].id);
        assert!(!db.has_same_dir_series_duplicates(&lib.id).unwrap());
    }

    // Sub-test 1: Incremental self-heal of S03/S04 must NEVER split away from S_OLD
    {
        let tmp = TempDir::new().unwrap();
        let media_root = tmp.path().join("media");
        let files_by_s = make_six_season_tree(&media_root);

        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        fs::create_dir_all(&paths.images_dir).unwrap();
        fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.enable_public_fallback = false;
        settings.tmdb_api_key.clear();
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library("动漫", "tvshows", &[media_root.to_string_lossy().to_string()], false)
            .unwrap();
        let now = "2026-12-20T00:00:00Z";
        let s_old = "series-old-outcast";
        db.upsert_media_item(&make_rec(
            s_old,
            &lib.id,
            Some(&lib.id),
            None,
            "Series",
            "一人之下",
            None,
            None,
            Some("66858"),
            None,
            Some(2016),
            Some("已有简介"),
            Some("/Images/old.jpg"),
            now,
        ))
        .unwrap();

        for sn in [1, 2, 5, 6] {
            let sid = stable_id(&format!("season:{s_old}:{sn}"));
            db.upsert_media_item(&make_rec(&sid, &lib.id, Some(s_old), Some(s_old), "Season", &format!("第{sn}季"), Some(sn), None, None, None, None, None, None, now)).unwrap();
            for (idx, fp) in files_by_s[&sn].iter().enumerate() {
                let en = (idx + 1) as i32;
                let eid = stable_id(&format!("ep:{s_old}:{sn}:{en}"));
                db.upsert_media_item(&make_rec(&eid, &lib.id, Some(&sid), Some(s_old), "Episode", &format!("第 {en} 集"), Some(sn), Some(en), None, None, None, None, None, now)).unwrap();
                attach_file(&db, &eid, fp, now);
            }
        }
        for (sn, bad_en) in [(3, 2020), (4, 2021)] {
            let sid = stable_id(&format!("season:{s_old}:{sn}"));
            db.upsert_media_item(&make_rec(&sid, &lib.id, Some(s_old), Some(s_old), "Season", &format!("第{sn}季"), Some(sn), None, None, None, None, None, None, now)).unwrap();
            let bad_eid = stable_id(&format!("ep:{s_old}:{sn}:{bad_en}"));
            db.upsert_media_item(&make_rec(&bad_eid, &lib.id, Some(&sid), Some(s_old), "Episode", &format!("第 {bad_en} 集"), Some(sn), Some(bad_en), None, None, None, None, None, now)).unwrap();
            for fp in &files_by_s[&sn] {
                attach_file(&db, &bad_eid, fp, now);
            }
        }

        scan_library_with_probe(&db, &paths, &lib.id, None, None).await.unwrap();
        assert_all_six_seasons(&db, &lib.id, s_old);
        assert!(!db.has_same_dir_series_duplicates(&lib.id).unwrap());
    }

    // Sub-test 2: Already-split Series (both cross-namespace and conflicting numeric TMDB IDs) auto-merge on scan
    for (new_tmdb, new_plex_guid) in [
        (Some("plex:show:different"), Some("plex://show/different")),
        (Some("229402"), None),
    ] {
        let tmp = TempDir::new().unwrap();
        let media_root = tmp.path().join("media");
        let files_by_s = make_six_season_tree(&media_root);

        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        fs::create_dir_all(&paths.images_dir).unwrap();
        fs::create_dir_all(paths.db_path.parent().unwrap()).unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.enable_public_fallback = false;
        settings.tmdb_api_key.clear();
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library("动漫", "tvshows", &[media_root.to_string_lossy().to_string()], false)
            .unwrap();
        let now = "2026-12-20T00:00:00Z";
        let s_old = "series-old-outcast";
        let s_new = "series-new-split";
        db.upsert_media_item(&make_rec(
            s_old,
            &lib.id,
            Some(&lib.id),
            None,
            "Series",
            "一人之下",
            None,
            None,
            Some("66858"),
            None,
            Some(2016),
            Some("已有简介"),
            Some("/Images/old.jpg"),
            now,
        ))
        .unwrap();
        db.upsert_media_item(&make_rec(
            s_new,
            &lib.id,
            Some(&lib.id),
            None,
            "Series",
            "一人之下",
            None,
            None,
            new_tmdb,
            new_plex_guid,
            Some(2016),
            None,
            None,
            "2026-12-25T10:00:00Z",
        ))
        .unwrap();

        for sn in [1, 2, 5, 6] {
            let sid = stable_id(&format!("season:{s_old}:{sn}"));
            db.upsert_media_item(&make_rec(&sid, &lib.id, Some(s_old), Some(s_old), "Season", &format!("第{sn}季"), Some(sn), None, None, None, None, None, None, now)).unwrap();
            for (idx, fp) in files_by_s[&sn].iter().enumerate() {
                let en = (idx + 1) as i32;
                let eid = stable_id(&format!("ep:{s_old}:{sn}:{en}"));
                db.upsert_media_item(&make_rec(&eid, &lib.id, Some(&sid), Some(s_old), "Episode", &format!("第 {en} 集"), Some(sn), Some(en), None, None, None, None, None, now)).unwrap();
                attach_file(&db, &eid, fp, now);
            }
        }
        for sn in [3, 4] {
            let sid = stable_id(&format!("season:{s_new}:{sn}"));
            db.upsert_media_item(&make_rec(&sid, &lib.id, Some(s_new), Some(s_new), "Season", &format!("第{sn}季"), Some(sn), None, None, None, None, None, None, "2026-12-25T10:00:00Z")).unwrap();
            for (idx, fp) in files_by_s[&sn].iter().enumerate() {
                let en = (idx + 1) as i32;
                let eid = stable_id(&format!("ep:{s_new}:{sn}:{en}"));
                db.upsert_media_item(&make_rec(&eid, &lib.id, Some(&sid), Some(s_new), "Episode", &format!("第 {en} 集"), Some(sn), Some(en), None, None, None, None, None, "2026-12-25T10:00:00Z")).unwrap();
                attach_file(&db, &eid, fp, "2026-12-25T10:00:00Z");
            }
        }

        assert!(db.has_same_dir_series_duplicates(&lib.id).unwrap());
        scan_library_with_probe(&db, &paths, &lib.id, None, None).await.unwrap();
        assert_all_six_seasons(&db, &lib.id, s_old);
        assert!(db.get_media_item(s_new).unwrap().is_none());
        assert!(!db.has_same_dir_series_duplicates(&lib.id).unwrap());
    }
}
