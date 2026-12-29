use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State as AxumState};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::core::probe::{MediaTools, ProbeManager};
use qnap_media_hub::db::Database;

/// 最小合法 1x1 透明 PNG
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[derive(Clone, Debug)]
struct RecordedReq {
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Option<Value>,
}

#[derive(Clone)]
struct MockState {
    base_url: String,
    total_hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<RecordedReq>>>,
}

impl MockState {
    fn record(
        &self,
        path: &str,
        query: &HashMap<String, String>,
        headers: &HeaderMap,
        body: Option<Value>,
    ) {
        self.total_hits.fetch_add(1, Ordering::SeqCst);
        let mut hmap = HashMap::new();
        for (k, v) in headers {
            if let Ok(s) = v.to_str() {
                hmap.insert(k.as_str().to_ascii_lowercase(), s.to_string());
            }
        }
        self.requests.lock().unwrap().push(RecordedReq {
            path: path.to_string(),
            query: query.clone(),
            headers: hmap,
            body,
        });
    }

    fn hits(&self) -> usize {
        self.total_hits.load(Ordering::SeqCst)
    }

    fn snapshot(&self) -> Vec<RecordedReq> {
        self.requests.lock().unwrap().clone()
    }
}

async fn spawn_mock_plex_provider() -> MockState {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let state = MockState {
        base_url: base_url.clone(),
        total_hits: Arc::new(AtomicUsize::new(0)),
        requests: Arc::new(Mutex::new(Vec::new())),
    };

    let router = Router::new()
        // 自描述 MediaProvider 发现（故意返回自定义 feature path 以验证动态解析）
        .route(
            "/",
            get(
                |AxumState(st): AxumState<MockState>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>| async move {
                    st.record("/", &q, &headers, None);
                    Json(json!({
                        "MediaProvider": {
                            "title": "Mock Plex Metadata",
                            "identifier": "tv.plex.provider.metadata",
                            "Feature": [
                                { "type": "match", "key": "/custom/matches" },
                                { "type": "metadata", "key": "/custom/metadata" },
                                { "type": "search", "key": "/custom/search" }
                            ]
                        }
                    }))
                },
            ),
        )
        // Match JSON POST
        .route(
            "/custom/matches",
            post(
                |AxumState(st): AxumState<MockState>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    st.record("/custom/matches", &q, &headers, Some(body.clone()));
                    let mtype = body.get("type").and_then(|v| v.as_i64()).unwrap_or(1);
                    let title = body
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_lowercase();
                    let poster = format!("{}/img/poster.png", st.base_url);

                    let items = if mtype == 2 || title.contains("andor") || title.contains("安多") {
                        vec![json!({
                            "ratingKey": "show555",
                            "guid": "plex://show/show555",
                            "type": "show",
                            "title": "安多",
                            "originalTitle": "Andor",
                            "year": 2022,
                            "summary": "叛军起源故事",
                            "thumb": poster
                        })]
                    } else if title.contains("arrival") || title.contains("降临") {
                        vec![json!({
                            "ratingKey": "mov999",
                            "guid": "plex://movie/mov999",
                            "type": "movie",
                            "title": "降临",
                            "originalTitle": "Arrival",
                            "year": 2016,
                            "summary": "语言学家破译外星文字",
                            "thumb": poster
                        })]
                    } else {
                        vec![json!({
                            "ratingKey": "mov123",
                            "guid": "plex://movie/mov123",
                            "type": "movie",
                            "title": "沙丘",
                            "originalTitle": "Dune",
                            "year": 2021,
                            "summary": "保罗·厄崔迪的命运之旅",
                            "thumb": poster
                        })]
                    };

                    Json(json!({ "MediaContainer": { "Metadata": items } }))
                },
            ),
        )
        // Metadata 详情 GET（Movie / Show）
        .route(
            "/custom/metadata/{key}",
            get(
                |AxumState(st): AxumState<MockState>,
                 AxumPath(key): AxumPath<String>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>| async move {
                    st.record(&format!("/custom/metadata/{key}"), &q, &headers, None);
                    let lang = headers
                        .get("x-plex-language")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("zh-CN");
                    let base = &st.base_url;

                    let meta = match key.as_str() {
                        "mov123" => {
                            let summary = if lang.eq_ignore_ascii_case("ja-JP") {
                                "砂の惑星の物語"
                            } else {
                                "保罗·厄崔迪在厄拉科斯的命运之旅"
                            };
                            json!({
                                "ratingKey": "mov123",
                                "guid": "plex://movie/mov123",
                                "type": "movie",
                                "title": "沙丘",
                                "originalTitle": "Dune",
                                "year": 2021,
                                "duration": 9300000,
                                "tagline": "恐惧是思维杀手",
                                "contentRating": "PG-13",
                                "summary": summary,
                                "originallyAvailableAt": "2021-10-22",
                                "audienceRating": 7.5,
                                "Guid": [
                                    { "id": "imdb://tt1160419" },
                                    { "id": "tmdb://438631" }
                                ],
                                "Rating": [
                                    { "image": "rottentomatoes://image.rating.ripe", "type": "critic", "value": 8.3 },
                                    { "image": "imdb://image.rating", "type": "audience", "value": 8.0 },
                                    { "image": "themoviedb://image.rating", "type": "audience", "value": 7.8 }
                                ],
                                "Genre": [{ "tag": "科幻" }, { "tag": "冒险" }],
                                "Studio": [{ "tag": "Legendary Pictures" }],
                                "Director": [{ "tag": "Denis Villeneuve", "thumb": format!("{base}/img/director.png") }],
                                "Role": [{ "tag": "Timothée Chalamet", "role": "Paul Atreides", "thumb": format!("{base}/img/actor.png") }],
                                "Collection": [{ "id": 726871, "tag": "沙丘系列" }],
                                "Image": [
                                    { "type": "coverPoster", "language": "zh", "url": format!("{base}/img/poster_zh.png") },
                                    { "type": "coverPoster", "language": "en", "url": format!("{base}/img/poster_en.png") },
                                    { "type": "background", "url": format!("{base}/img/bg.png") },
                                    { "type": "clearLogo", "url": format!("{base}/img/logo.png") }
                                ]
                            })
                        }
                        "mov999" => json!({
                            "ratingKey": "mov999",
                            "guid": "plex://movie/mov999",
                            "type": "movie",
                            "title": "降临",
                            "originalTitle": "Arrival",
                            "year": 2016,
                            "duration": 6960000,
                            "tagline": "为何而来",
                            "contentRating": "PG-13",
                            "summary": "语言学家路易丝尝试与外星生命沟通",
                            "originallyAvailableAt": "2016-11-11",
                            "Guid": [
                                { "id": "imdb://tt2543164" },
                                { "id": "tmdb://329865" }
                            ],
                            "Rating": [
                                { "image": "imdb://image.rating", "type": "audience", "value": 7.9 }
                            ],
                            "Genre": [{ "tag": "科幻" }],
                            "Image": [
                                { "type": "coverPoster", "language": "zh", "url": format!("{base}/img/poster_zh.png") },
                                { "type": "background", "url": format!("{base}/img/bg.png") }
                            ]
                        }),
                        "show555" => json!({
                            "ratingKey": "show555",
                            "guid": "plex://show/show555",
                            "type": "show",
                            "title": "安多",
                            "originalTitle": "Andor",
                            "year": 2022,
                            "tagline": "反抗从这里开始",
                            "contentRating": "TV-14",
                            "summary": "卡西安·安多踏上反抗帝国之路",
                            "originallyAvailableAt": "2022-09-21",
                            "Guid": [
                                { "id": "imdb://tt9253284" },
                                { "id": "tmdb://83867" }
                            ],
                            "Rating": [
                                { "image": "imdb://image.rating", "type": "audience", "value": 8.4 }
                            ],
                            "Genre": [{ "tag": "科幻" }, { "tag": "剧情" }],
                            "Image": [
                                { "type": "coverPoster", "language": "zh", "url": format!("{base}/img/poster_zh.png") },
                                { "type": "background", "url": format!("{base}/img/bg.png") }
                            ]
                        }),
                        _ => return (StatusCode::NOT_FOUND, Json(json!({}))).into_response(),
                    };

                    (
                        StatusCode::OK,
                        Json(json!({ "MediaContainer": { "Metadata": [meta] } })),
                    )
                        .into_response()
                },
            ),
        )
        // Children（季列表与分集列表）
        .route(
            "/custom/metadata/{key}/children",
            get(
                |AxumState(st): AxumState<MockState>,
                 AxumPath(key): AxumPath<String>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>| async move {
                    st.record(
                        &format!("/custom/metadata/{key}/children"),
                        &q,
                        &headers,
                        None,
                    );
                    let base = &st.base_url;
                    let list = match key.as_str() {
                        "show555" => vec![json!({
                            "ratingKey": "sea555s1",
                            "index": 1,
                            "title": "第一季：黎明前",
                            "summary": "DVD 顺序第一季",
                            "thumb": format!("{base}/img/season1.png")
                        })],
                        "sea555s1" => vec![json!({
                            "ratingKey": "ep555s1e1",
                            "index": 1,
                            "title": "卡萨",
                            "summary": "卡西安寻找失散的妹妹",
                            "originallyAvailableAt": "2022-09-21",
                            "duration": 2520000,
                            "audienceRating": 7.6,
                            "thumb": format!("{base}/img/ep1.png")
                        })],
                        _ => vec![],
                    };
                    Json(json!({ "MediaContainer": { "Metadata": list } }))
                },
            ),
        )
        // 图片端点（1x1 PNG）
        .route(
            "/img/{name}",
            get(
                |AxumState(st): AxumState<MockState>,
                 AxumPath(name): AxumPath<String>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>| async move {
                    st.record(&format!("/img/{name}"), &q, &headers, None);
                    ([(header::CONTENT_TYPE, "image/png")], PNG_1X1)
                },
            ),
        )
        .with_state(state.clone());

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    state
}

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

async fn send_text(app: &Router, req: Request<Body>) -> (StatusCode, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = collect_bytes(resp.into_body()).await;
    (st, String::from_utf8_lossy(&bytes).to_string())
}

#[test]
fn schema_migrates_v5_database_to_v9_idempotently() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("legacy_v5.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(qnap_media_hub::db::schema::INIT_SQL).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
            INSERT INTO schema_migrations VALUES (1, '2026-12-20T00:00:00Z');
            INSERT INTO libraries (id, name, collection_type, paths_json, created_at)
                VALUES ('lib-old', '旧电影库', 'movies', '["/media/old"]', '2026-12-20T00:00:00Z');
            INSERT INTO media_items (id, library_id, item_type, title, sort_title, date_added, updated_at)
                VALUES ('item-old', 'lib-old', 'Movie', 'Old Movie', 'old movie', '2026-12-20T00:00:00Z', '2026-12-20T00:00:00Z');
            "#,
        )
        .unwrap();
    }

    // 首次打开自动升级至 v6
    let db1 = Database::open(&db_path).unwrap();
    let lib = db1.get_library("lib-old").unwrap().unwrap();
    assert_eq!(lib.agent, "auto");
    let item = db1.get_media_item("item-old").unwrap().unwrap();
    assert_eq!(item.plex_guid, None);

    let conn_check = Connection::open(&db_path).unwrap();
    let ver: i32 = conn_check
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, qnap_media_hub::db::migrations::LATEST_SCHEMA_VERSION);

    // 再次打开确认幂等且数据保留
    drop(db1);
    let db2 = Database::open(&db_path).unwrap();
    assert_eq!(db2.get_library("lib-old").unwrap().unwrap().name, "旧电影库");
    assert_eq!(
        db2.get_media_item("item-old").unwrap().unwrap().title,
        "Old Movie"
    );
}

#[tokio::test]
async fn plex_default_scraper_full_e2e_with_mock_provider() {
    let mock = spawn_mock_plex_provider().await;
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("media").join("Movies");
    let tv_dir = tmp.path().join("media").join("TV");
    let local_dir = tmp.path().join("media").join("LocalOnly");
    let none_dir = tmp.path().join("media").join("NoneOnly");

    fs::create_dir_all(&movies_dir).unwrap();
    fs::create_dir_all(&tv_dir).unwrap();
    fs::create_dir_all(&local_dir).unwrap();
    fs::create_dir_all(&none_dir).unwrap();

    fs::write(movies_dir.join("Dune.2021.1080p.mkv"), b"dune-bytes").unwrap();
    let andor_dir = tv_dir.join("Andor (2022)");
    fs::create_dir_all(&andor_dir).unwrap();
    fs::write(andor_dir.join("Andor.S01E01.1080p.mkv"), b"andor-ep1").unwrap();
    fs::write(local_dir.join("Home.Clip.2023.mkv"), b"local-clip").unwrap();
    fs::write(none_dir.join("Personal.Note.2024.mkv"), b"none-clip").unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let probe = ProbeManager::new(MediaTools { ffprobe_path: None });
    let state = AppState::with_probe(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths.clone()),
        db,
        probe,
    );
    let app = build_app(state);

    // 1. 管理员登录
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
    assert_eq!(st, StatusCode::OK, "login failed: {login}");
    let token = login["token"].as_str().unwrap().to_string();

    // 2. 配置全局 Plex 默认刮削提供端为本地 Mock
    let (st, cur_settings) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut updated = cur_settings;
    updated["plex_metadata_enabled"] = json!(true);
    updated["plex_metadata_url"] = json!(mock.base_url);
    updated["plex_metadata_token"] = json!("my-test-plex-token");
    updated["plex_metadata_country"] = json!("US");
    updated["plex_ratings_source"] = json!("imdb");
    updated["plex_show_ordering"] = json!("tmdbAiring");
    updated["plex_use_original_title"] = json!(false);
    updated["plex_localized_artwork"] = json!(true);
    updated["enable_public_fallback"] = json!(false);
    updated["tmdb_api_key"] = json!("");

    let (st, save_res) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(updated.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "save settings failed: {save_res}");

    // 3. 测试连通性 POST /api/admin/network/test-agent?target=plex
    let (st, test_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/network/test-agent?target=plex")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "test-agent failed: {test_res}");
    assert_eq!(test_res["ok"], json!(true));
    assert_eq!(test_res["provider"], json!("plex_metadata"));
    assert_eq!(test_res["feature_count"], json!(3));

    // 4. 创建电影库（tv.plex.agents.movie，开启 use_original_title、ratings_source=imdb、auto_collection_threshold=1）
    let (st, movie_lib) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "Plex Movies",
                    "collection_type": "movies",
                    "paths": [movies_dir.to_string_lossy()],
                    "prefer_nfo": false,
                    "auto_collections": true,
                    "language": "zh-CN",
                    "agent": "tv.plex.agents.movie",
                    "agent_prefs": {
                        "country": "CN",
                        "ratings_source": "imdb",
                        "use_original_title": true,
                        "localized_artwork": true,
                        "auto_collection_threshold": 1
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create movie lib failed: {movie_lib}");
    let movie_lib_id = movie_lib["id"].as_str().unwrap().to_string();

    // 扫描电影库
    let (st, scan_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/libraries/{movie_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "movie scan failed: {scan_res}");

    // 校验电影请求头与协议字段
    let reqs = mock.snapshot();
    let match_req = reqs
        .iter()
        .find(|r| r.path == "/custom/matches")
        .expect("should hit dynamic match path");
    assert_eq!(
        match_req.headers.get("x-plex-token").map(String::as_str),
        Some("my-test-plex-token")
    );
    assert_eq!(
        match_req.headers.get("x-plex-language").map(String::as_str),
        Some("zh-CN")
    );
    assert_eq!(
        match_req.headers.get("x-plex-country").map(String::as_str),
        Some("CN")
    );
    assert_eq!(
        match_req
            .headers
            .get("x-plex-provider-version")
            .map(String::as_str),
        Some("5.1")
    );
    assert!(match_req
        .headers
        .get("x-plex-client-identifier")
        .map(|s| !s.is_empty())
        .unwrap_or(false));
    assert_eq!(match_req.body.as_ref().and_then(|b| b.get("type")), Some(&json!(1)));

    // 校验入库电影数据
    let (st, media_list) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={movie_lib_id}&types=Movie"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let movies = media_list["items"].as_array().unwrap();
    assert_eq!(movies.len(), 1);
    let dune = &movies[0];
    let dune_id = dune["id"].as_str().unwrap().to_string();
    assert_eq!(dune["title"], json!("Dune")); // use_original_title = true
    assert_eq!(dune["plex_guid"], json!("plex://movie/mov123"));
    assert_eq!(dune["tmdb_id"], json!("438631"));
    assert_eq!(dune["imdb_id"], json!("tt1160419"));
    assert_eq!(dune["rating"], json!(8.0)); // ratings_source = imdb
    assert_eq!(dune["tagline"], json!("恐惧是思维杀手"));
    assert_eq!(dune["content_rating"], json!("PG-13"));
    assert!(dune["image_paths"]["primary"].as_str().is_some());
    assert!(dune["image_paths"]["backdrop"].as_str().is_some());
    assert!(dune["image_paths"]["logo"].as_str().is_some());

    // 确认自动合集已创建（auto_collection_threshold = 1）
    let (st, cols) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/collections")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        cols.as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "沙丘系列"),
        "expected auto collection 沙丘系列 in {cols}"
    );

    // 5. 创建并扫描剧集库（tv.plex.agents.series + showOrdering = tvdbDvd）
    let (st, tv_lib) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "Plex TV",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "prefer_nfo": false,
                    "agent": "tv.plex.agents.series",
                    "agent_prefs": {
                        "show_ordering": "tvdbDvd",
                        "use_season_titles": true
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create tv lib failed: {tv_lib}");
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    let (st, tv_scan) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "tv scan failed: {tv_scan}");

    let reqs_tv = mock.snapshot();
    let season_req = reqs_tv
        .iter()
        .find(|r| r.path == "/custom/metadata/show555/children")
        .expect("should fetch seasons");
    assert_eq!(
        season_req.query.get("episodeOrder").map(String::as_str),
        Some("tvdbDvd")
    );

    let (st, seasons_list) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={tv_lib_id}&types=Season"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seasons_list["items"][0]["title"], json!("第一季：黎明前"));

    let (st, eps_list) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={tv_lib_id}&types=Episode"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps_list["items"][0]["title"], json!("卡萨"));

    // 6. 搜索接口（tmdb/search 与 metadata/search 别名）及 Fix Match 绑定 plex:movie:<key>
    let (st, s1) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/tmdb/search?q=Arrival&type=movie&agent=plex")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "tmdb/search failed: {s1}");
    assert_eq!(s1[0]["source"], json!("plex"));
    assert_eq!(s1[0]["tmdb_id"], json!("plex:movie:mov999"));

    let (st, s2) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/metadata/search?q=Arrival&type=movie&agent=plex")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "metadata/search failed: {s2}");
    assert_eq!(s2[0]["tmdb_id"], json!("plex:movie:mov999"));

    // 7. Plex XML 输出 guid="plex://..." 与 <Guid id="tmdb://..."/> / <Guid id="imdb://..."/> 及 /system/agents
    let (st, xml) = send_text(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/library/metadata/{dune_id}?X-Plex-Token={token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "plex metadata xml failed: {xml}");
    assert!(xml.contains(r#"guid="plex://movie/mov123""#), "xml={xml}");
    assert!(xml.contains(r#"<Guid id="tmdb://438631""#), "xml={xml}");
    assert!(xml.contains(r#"<Guid id="imdb://tt1160419""#), "xml={xml}");

    let (st, agents_xml) = send_text(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/system/agents?X-Plex-Token={token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "system/agents failed: {agents_xml}");
    assert!(agents_xml.contains(r#"identifier="tv.plex.agents.movie""#));
    assert!(agents_xml.contains(r#"identifier="tv.plex.agents.series""#));
    assert!(agents_xml.contains(r#"identifier="tv.plex.agents.localmedia""#));
    assert!(agents_xml.contains(r#"identifier="tv.plex.agents.none""#));

    // 8. 单条目刷新尊重 locked_fields 与 item_prefs.languageOverride
    let (st, put_res) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/api/admin/media/{dune_id}"))
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "title": "手动锁定标题",
                    "locked_fields": ["title"],
                    "item_prefs": { "languageOverride": "ja-JP" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update media failed: {put_res}");

    let (st, refreshed) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/media/{dune_id}/refresh"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "refresh media failed: {refreshed}");
    assert_eq!(refreshed["title"], json!("手动锁定标题"));
    assert_eq!(refreshed["overview"], json!("砂の惑星の物語"));
    assert!(
        mock.snapshot().iter().any(|r| {
            r.path == "/custom/metadata/mov123"
                && r.headers.get("x-plex-language").map(String::as_str) == Some("ja-JP")
        }),
        "expected refresh request with X-Plex-Language: ja-JP"
    );

    // Fix Match 绑定到 plex:movie:mov999
    let (st, rematched) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/media/{dune_id}/rematch"))
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "tmdb_id": "plex:movie:mov999" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rematch failed: {rematched}");
    assert_eq!(rematched["plex_guid"], json!("plex://movie/mov999"));
    assert_eq!(rematched["tmdb_id"], json!("329865"));

    // 9. tv.plex.agents.localmedia 与 tv.plex.agents.none 零外网请求
    let hits_before_local = mock.hits();
    for (name, path, agent) in [
        ("Local Lib", local_dir, "tv.plex.agents.localmedia"),
        ("None Lib", none_dir, "tv.plex.agents.none"),
    ] {
        let (st, lib_res) = send_json(
            &app,
            Request::builder()
                .method("POST")
                .uri("/api/admin/libraries")
                .header("x-emby-token", &token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": name,
                        "collection_type": "movies",
                        "paths": [path.to_string_lossy()],
                        "agent": agent
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create {name} failed: {lib_res}");
        let lid = lib_res["id"].as_str().unwrap();
        let (st, sres) = send_json(
            &app,
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/libraries/{lid}/scan"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "scan {name} failed: {sres}");
    }
    assert_eq!(
        mock.hits(),
        hits_before_local,
        "localmedia/none libraries must not hit external provider"
    );
}

#[tokio::test]
async fn plex_scraper_concurrency_rate_limit_and_circuit_breaker() {
    use std::sync::atomic::AtomicU16;
    use std::time::Duration;

    use qnap_media_hub::core::plex_agent::{
        compute_metadata_concurrency, PlexAgentClient, ProviderHealthStatus,
    };
    use qnap_media_hub::db::AppSettings;

    // 第二个不同端口的 Mock 服务，用于验证跨域重定向时自动剥离 X-Plex-* 头
    let redir_headers: Arc<Mutex<HashMap<String, String>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let rh_clone = redir_headers.clone();
    let target_router = Router::new().route(
        "/target",
        get(move |headers: HeaderMap| {
            let rh = rh_clone.clone();
            async move {
                let mut m = HashMap::new();
                for (k, v) in &headers {
                    if let Ok(s) = v.to_str() {
                        m.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                    }
                }
                *rh.lock().unwrap() = m;
                Json(json!({
                    "MediaContainer": {
                        "Metadata": [{
                            "ratingKey": "redir1",
                            "guid": "plex://movie/redir1",
                            "title": "Redirected Movie",
                            "year": 2024
                        }]
                    }
                }))
            }
        }),
    );
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_url = format!("http://{}/target", target_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(target_listener, target_router).await;
    });

    #[derive(Clone)]
    struct LimitMockState {
        status_override: Arc<AtomicU16>,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
        match_hits: Arc<AtomicUsize>,
        meta_hits: Arc<AtomicUsize>,
        target_url: String,
    }

    let lstate = LimitMockState {
        status_override: Arc::new(AtomicU16::new(200)),
        in_flight: Arc::new(AtomicUsize::new(0)),
        max_in_flight: Arc::new(AtomicUsize::new(0)),
        match_hits: Arc::new(AtomicUsize::new(0)),
        meta_hits: Arc::new(AtomicUsize::new(0)),
        target_url,
    };

    let router = Router::new()
        .route(
            "/",
            get(|AxumState(st): AxumState<LimitMockState>| async move {
                let code = st.status_override.load(Ordering::SeqCst);
                if code != 200 {
                    return (
                        StatusCode::from_u16(code).unwrap(),
                        Json(json!({ "error": "forced" })),
                    )
                        .into_response();
                }
                Json(json!({
                    "MediaProvider": {
                        "title": "Limit Mock",
                        "identifier": "tv.plex.provider.metadata",
                        "Feature": [
                            { "type": "match", "key": "/library/metadata/matches" },
                            { "type": "metadata", "key": "/library/metadata" }
                        ]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/metadata/matches",
            post(|AxumState(st): AxumState<LimitMockState>| async move {
                st.match_hits.fetch_add(1, Ordering::SeqCst);
                let code = st.status_override.load(Ordering::SeqCst);
                if code == 429 {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, "1")],
                        Json(json!({ "error": "rate limited" })),
                    )
                        .into_response();
                }
                if code != 200 {
                    return (
                        StatusCode::from_u16(code).unwrap(),
                        Json(json!({ "error": "err" })),
                    )
                        .into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "Metadata": [{
                            "ratingKey": "m1",
                            "guid": "plex://movie/m1",
                            "title": "Dune",
                            "year": 2021
                        }]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/metadata/{key}",
            get(
                |AxumState(st): AxumState<LimitMockState>, AxumPath(key): AxumPath<String>| async move {
                    if key == "redir1" {
                        return (
                            StatusCode::FOUND,
                            [(header::LOCATION, st.target_url.clone())],
                            "",
                        )
                            .into_response();
                    }
                    st.meta_hits.fetch_add(1, Ordering::SeqCst);
                    let cur = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut prev = st.max_in_flight.load(Ordering::SeqCst);
                    while cur > prev {
                        match st.max_in_flight.compare_exchange(
                            prev,
                            cur,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => break,
                            Err(actual) => prev = actual,
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    st.in_flight.fetch_sub(1, Ordering::SeqCst);
                    Json(json!({
                        "MediaContainer": {
                            "Metadata": [{
                                "ratingKey": key,
                                "guid": format!("plex://movie/{key}"),
                                "title": format!("Movie {key}"),
                                "year": 2024
                            }]
                        }
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(lstate.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    PlexAgentClient::reset_provider_state(&base_url);
    let settings = AppSettings {
        plex_metadata_enabled: true,
        plex_metadata_url: base_url.clone(),
        plex_metadata_token: "secret-plex-token".to_string(),
        ..Default::default()
    };
    let client = PlexAgentClient::from_settings(&settings, None, None, "test-client-id-123")
        .expect("should build client");

    // 预热 discovery 缓存
    assert!(client.discover().await.is_ok());

    // A: 并发闸门硬上限（<= hardware_concurrency>=3 ? 3 : 1）
    let mut handles = Vec::new();
    for i in 0..8 {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            c.fetch_movie_by_key_fresh(&format!("conc{i}"), false).await
        }));
    }
    for h in handles {
        assert!(h.await.unwrap().is_ok());
    }
    let max_seen = lstate.max_in_flight.load(Ordering::SeqCst);
    let cap = compute_metadata_concurrency();
    assert!(max_seen >= 1 && max_seen <= cap && max_seen <= 3, "max_seen={max_seen}, cap={cap}");

    // B: 429 + Retry-After: 1 熔断，立即中止双语变体重试并在冷却期内拦下后续请求
    lstate.status_override.store(429, Ordering::SeqCst);
    let err = client
        .search_movies("沙丘 Dune", Some(2021), None, None, None, false)
        .await
        .expect_err("429 should fail");
    assert!(err.contains("429"), "unexpected error: {err}");
    assert_eq!(lstate.match_hits.load(Ordering::SeqCst), 1, "variant loop must abort on 429");
    assert_eq!(client.provider_status().status, ProviderHealthStatus::Throttled);
    assert!(client.is_in_cooldown());

    // 冷却期内二次调用必须直接本地拦截（零新增 HTTP 请求）
    let err2 = client
        .search_movies("沙丘 Dune", Some(2021), None, None, None, false)
        .await
        .expect_err("cooldown should block");
    assert!(err2.contains("冷却"), "unexpected cooldown err: {err2}");
    assert_eq!(lstate.match_hits.load(Ordering::SeqCst), 1);

    // 等待 Retry-After 过期并恢复 200
    tokio::time::sleep(Duration::from_millis(1150)).await;
    lstate.status_override.store(200, Ordering::SeqCst);
    let ok_res = client
        .search_movies("沙丘 Dune", Some(2021), None, None, None, false)
        .await
        .expect("should recover after Retry-After");
    assert_eq!(ok_res.len(), 1);
    assert_eq!(client.provider_status().status, ProviderHealthStatus::Online);

    // C: 401 Unauthorized 熔断 & discover_fresh() 强制恢复
    lstate.status_override.store(401, Ordering::SeqCst);
    let _ = client
        .search_movies("Interstellar", Some(2014), None, None, None, true)
        .await
        .expect_err("401 should fail");
    assert_eq!(client.provider_status().status, ProviderHealthStatus::Unauthorized);
    assert!(client.is_in_cooldown());
    lstate.status_override.store(200, Ordering::SeqCst);
    assert!(client.discover_fresh().await.is_ok());
    assert_eq!(client.provider_status().status, ProviderHealthStatus::Online);

    // D: 跨域重定向自动剥离 X-Plex-* 头
    let redir_meta = client
        .fetch_movie_by_key("redir1", false)
        .await
        .expect("cross-origin redirect should succeed");
    assert_eq!(redir_meta.title, "Redirected Movie");
    let got_headers = redir_headers.lock().unwrap().clone();
    assert!(!got_headers.contains_key("x-plex-token"), "headers={got_headers:?}");
    assert!(!got_headers.contains_key("x-plex-client-identifier"), "headers={got_headers:?}");

    // E: 短周期响应缓存去重（相同 key 两次调用仅打 1 次 HTTP）
    let before_hits = lstate.meta_hits.load(Ordering::SeqCst);
    let m1 = client.fetch_movie_by_key("cached1", false).await.unwrap();
    let m2 = client.fetch_movie_by_key("cached1", false).await.unwrap();
    assert_eq!(m1.title, m2.title);
    assert_eq!(lstate.meta_hits.load(Ordering::SeqCst) - before_hits, 1);

    PlexAgentClient::reset_provider_state(&base_url);
}

#[tokio::test]
async fn movie_scan_overwrites_filename_like_nfo_title_and_heals_on_rescan() {
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let movie_dir = media_dir.join("Mojin.The.Worm.Valley.2018");
    fs::create_dir_all(&movie_dir).unwrap();
    let video_path = movie_dir.join("Mojin.The.Worm.Valley.2018.1080p.mkv");
    fs::write(&video_path, b"fake-video-content-mojin").unwrap();
    fs::write(
        movie_dir.join("Mojin.The.Worm.Valley.2018.1080p.nfo"),
        r#"<movie>
            <title>Mojin.The.Worm.Valley.2018.1080p</title>
            <year>2018</year>
            <fileinfo><streamdetails><video><title>Mojin.The.Worm.Valley.2018.1080p</title></video></streamdetails></fileinfo>
            <uniqueid type="imdb">tt1160419</uniqueid>
        </movie>"#,
    )
    .unwrap();

    // 本地 Mock Plex Provider：返回中文正式片名「云南虫谷」
    let mock_router = Router::new()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaProvider": {
                        "title": "Title Fix Mock",
                        "identifier": "tv.plex.provider.metadata",
                        "Feature": [
                            { "type": "match", "key": "/library/metadata/matches" },
                            { "type": "metadata", "key": "/library/metadata" }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/library/metadata/matches",
            post(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Metadata": [{
                            "ratingKey": "mojin2018",
                            "guid": "plex://movie/mojin2018",
                            "title": "云南虫谷",
                            "originalTitle": "Mojin: The Worm Valley",
                            "year": 2018
                        }]
                    }
                }))
            }),
        )
        .route(
            "/library/metadata/mojin2018",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Metadata": [{
                            "ratingKey": "mojin2018",
                            "guid": "plex://movie/mojin2018",
                            "title": "云南虫谷",
                            "originalTitle": "Mojin: The Worm Valley",
                            "year": 2018,
                            "summary": "胡八一一行人深入云南虫谷寻找雮尘珠。",
                            "Guid": [
                                { "id": "imdb://tt1160419" },
                                { "id": "tmdb://568160" }
                            ]
                        }]
                    }
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let data_dir = tmp.path().join("data");
    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let probe = ProbeManager::new(MediaTools { ffprobe_path: None });
    let state = AppState::with_probe(
        Arc::new(AppConfig { port: 8621, ..cfg }),
        Arc::new(paths.clone()),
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
    assert_eq!(st, StatusCode::OK, "login failed: {login}");
    let token = login["token"].as_str().unwrap().to_string();

    // 配置 Plex Provider
    let (st, cur_settings) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut updated = cur_settings;
    updated["plex_metadata_enabled"] = json!(true);
    updated["plex_metadata_url"] = json!(mock_url);
    updated["plex_metadata_token"] = json!("tok-title-fix");
    updated["prefer_local_assets"] = json!(true);
    updated["enable_public_fallback"] = json!(false);
    updated["tmdb_api_key"] = json!("");
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(updated.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 创建并扫描电影库
    let (st, lib_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "Movies",
                    "collection_type": "movies",
                    "paths": [media_dir.to_string_lossy()],
                    "prefer_nfo": true,
                    "agent": "tv.plex.agents.movie"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create lib failed: {lib_res}");
    let lib_id = lib_res["id"].as_str().unwrap().to_string();

    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, list1) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={lib_id}&types=Movie"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list1["items"][0]["title"], json!("云南虫谷"));
    let item_id = list1["items"][0]["id"].as_str().unwrap().to_string();

    // 模拟修复前的存量记录：文件指纹未变，但数据库里标题仍是原始文件名
    {
        let conn = Connection::open(&paths.db_path).unwrap();
        conn.execute(
            "UPDATE media_items SET title = 'Mojin.The.Worm.Valley.2018.1080p' WHERE id = ?1",
            [&item_id],
        )
        .unwrap();
    }

    // 再次扫描，必须自动触发重刮自愈为「云南虫谷」
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, list2) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={lib_id}&types=Movie"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list2["items"][0]["title"], json!("云南虫谷"));

    qnap_media_hub::core::plex_agent::PlexAgentClient::reset_provider_state(&mock_url);
}

#[tokio::test]
async fn anime_absolute_episode_and_season_year_fallback_e2e() {
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("anime");
    let one_piece_dir = media_dir.join("海贼王.One.Piece");
    fs::create_dir_all(&one_piece_dir).unwrap();
    // 绝对集号 E0005：第 1 季仅 3 集，应跨季映射到第 2 季第 2 集的标题「海上餐厅」
    fs::write(
        one_piece_dir.join("One.Piece.S01E0005.1999.2160p.WEB-DL.H265.AAC-HHWEB.mp4"),
        b"fake-op-ep5",
    )
    .unwrap();
    // 季播年份 2018：Mock 仅在 year 为空时返回「进击的巨人」，验证无年份兜底与季号剥离
    fs::write(
        media_dir.join("[进击的巨人 第三季].Attack.on.Titan.2018.S03E01.1080p.30fps.KKTV.WEB-DL.AVC.AAC-QHstudio.mp4"),
        b"fake-aot-s3e1",
    )
    .unwrap();

    let mock_router = Router::new()
        .route(
            "/",
            get(|| async move {
                Json(json!({
                    "MediaProvider": {
                        "title": "Mock Plex Anime",
                        "identifier": "tv.plex.provider.metadata",
                        "Feature": [
                            { "type": "match", "key": "/tv/matches" },
                            { "type": "metadata", "key": "/tv/metadata" }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/tv/matches",
            post(|Json(body): Json<Value>| async move {
                let title = body
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                let has_year = body.get("year").is_some();
                if title.contains("one piece") || title.contains("海贼王") {
                    return Json(json!({
                        "MediaContainer": {
                            "Metadata": [{
                                "ratingKey": "op100",
                                "guid": "plex://show/op100",
                                "type": "show",
                                "title": "航海王",
                                "originalTitle": "One Piece",
                                "year": 1999
                            }]
                        }
                    }));
                }
                if (title.contains("attack on titan") || title.contains("进击的巨人")) && !has_year {
                    return Json(json!({
                        "MediaContainer": {
                            "Metadata": [{
                                "ratingKey": "aot200",
                                "guid": "plex://show/aot200",
                                "type": "show",
                                "title": "进击的巨人",
                                "originalTitle": "Attack on Titan",
                                "year": 2013
                            }]
                        }
                    }));
                }
                Json(json!({ "MediaContainer": { "Metadata": [] } }))
            }),
        )
        .route(
            "/tv/metadata/{key}",
            get(|AxumPath(key): AxumPath<String>| async move {
                let meta = if key == "op100" {
                    json!({
                        "ratingKey": "op100",
                        "guid": "plex://show/op100",
                        "type": "show",
                        "title": "航海王",
                        "originalTitle": "One Piece",
                        "year": 1999,
                        "summary": "草帽一伙的冒险",
                        "Guid": [{ "id": "tmdb://37854" }]
                    })
                } else {
                    json!({
                        "ratingKey": "aot200",
                        "guid": "plex://show/aot200",
                        "type": "show",
                        "title": "进击的巨人",
                        "originalTitle": "Attack on Titan",
                        "year": 2013,
                        "summary": "人类对抗巨人的故事",
                        "Guid": [{ "id": "tmdb://1429" }]
                    })
                };
                Json(json!({ "MediaContainer": { "Metadata": [meta] } }))
            }),
        )
        .route(
            "/tv/metadata/{key}/children",
            get(|AxumPath(key): AxumPath<String>| async move {
                let items = match key.as_str() {
                    "op100" => vec![
                        json!({ "ratingKey": "op_s1", "index": 1, "title": "第 1 季" }),
                        json!({ "ratingKey": "op_s2", "index": 2, "title": "第 2 季" }),
                    ],
                    "op_s1" => vec![
                        json!({ "ratingKey": "op_e1", "index": 1, "title": "我是路飞" }),
                        json!({ "ratingKey": "op_e2", "index": 2, "title": "大剑豪现身" }),
                        json!({ "ratingKey": "op_e3", "index": 3, "title": "蒙卡vs路飞" }),
                    ],
                    "op_s2" => vec![
                        json!({ "ratingKey": "op_e4", "index": 1, "title": "路飞的过去" }),
                        json!({ "ratingKey": "op_e5", "index": 2, "title": "海上餐厅" }),
                        json!({ "ratingKey": "op_e6", "index": 3, "title": "黑足山治" }),
                    ],
                    "aot200" => vec![
                        json!({ "ratingKey": "aot_s3", "index": 3, "title": "王政篇" }),
                    ],
                    "aot_s3" => vec![
                        json!({ "ratingKey": "aot_s3e1", "index": 1, "title": "狼烟" }),
                    ],
                    _ => vec![],
                };
                Json(json!({ "MediaContainer": { "Metadata": items } }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let data_dir = tmp.path().join("data");
    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let probe = ProbeManager::new(MediaTools { ffprobe_path: None });
    let state = AppState::with_probe(
        Arc::new(AppConfig { port: 8622, ..cfg }),
        Arc::new(paths.clone()),
        db,
        probe,
    );
    let app = build_app(state);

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
    assert_eq!(st, StatusCode::OK, "login failed: {login}");
    let token = login["token"].as_str().unwrap().to_string();

    let (st, cur_settings) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut updated = cur_settings;
    updated["plex_metadata_enabled"] = json!(true);
    updated["plex_metadata_url"] = json!(mock_url);
    updated["plex_metadata_token"] = json!("tok-anime-e2e");
    updated["prefer_local_assets"] = json!(true);
    updated["enable_public_fallback"] = json!(false);
    updated["tmdb_api_key"] = json!("");
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/settings")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(updated.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, lib_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "Anime",
                    "collection_type": "tvshows",
                    "paths": [media_dir.to_string_lossy()],
                    "prefer_nfo": true,
                    "agent": "tv.plex.agents.series"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create lib failed: {lib_res}");
    let lib_id = lib_res["id"].as_str().unwrap().to_string();

    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, series_res) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={lib_id}&types=Series"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_titles: Vec<&str> = series_res["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|it| it["title"].as_str())
        .collect();
    assert!(series_titles.contains(&"航海王"), "series={series_titles:?}");
    assert!(series_titles.contains(&"进击的巨人"), "series={series_titles:?}");

    let (st, eps_res) = send_json(
        &app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/admin/media?library_id={lib_id}&types=Episode"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let eps = eps_res["items"].as_array().unwrap();
    assert!(
        eps.iter().any(|e| {
            e["season_number"] == json!(1)
                && e["episode_number"] == json!(5)
                && e["title"] == json!("海上餐厅")
        }),
        "expected mapped S01E05 -> 海上餐厅, got {eps:?}"
    );
    assert!(
        eps.iter().any(|e| {
            e["season_number"] == json!(3)
                && e["episode_number"] == json!(1)
                && e["title"] == json!("狼烟")
        }),
        "expected AOT S03E01 -> 狼烟, got {eps:?}"
    );

    qnap_media_hub::core::plex_agent::PlexAgentClient::reset_provider_state(&mock_url);
}
