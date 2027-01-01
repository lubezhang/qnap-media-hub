use std::fs;
use std::sync::Arc;

use axum::body::Body;
use http::{header, Request, StatusCode};
use http_body_util_stub::collect_bytes;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::db::Database;

mod http_body_util_stub {
    use axum::body::Body;
    use futures_util::StreamExt;
    pub async fn collect_bytes(body: Body) -> Vec<u8> {
        let mut out = Vec::new();
        let mut stream = body.into_data_stream();
        while let Some(Ok(chunk)) = stream.next().await {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

fn seed_test_admin(db: &Database) {
    if !db.has_admin_user().unwrap_or(false) {
        db.create_user("admin", "test_admin_pw", true).unwrap();
    }
}

fn disable_online_scrapers(db: &Database) {
    seed_test_admin(db);
    let mut s = db.get_settings().unwrap_or_default();
    s.plex_metadata_enabled = false;
    s.enable_public_fallback = false;
    db.save_settings(&s).unwrap();
}

async fn send_json(
    app: &axum::Router,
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

#[tokio::test]
async fn infuse_direct_mode_full_flow() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("media").join("Movies");
    let tv_dir = tmp.path().join("media").join("TV");
    let movie_sub = movies_dir.join("Inception (2010)");
    let show_dir = tv_dir.join("Severance (2022)");
    let season_dir = show_dir.join("Season 01");
    let qnap_thumb = movies_dir.join(".@__thumb");

    fs::create_dir_all(&movie_sub).unwrap();
    fs::create_dir_all(&season_dir).unwrap();
    fs::create_dir_all(&qnap_thumb).unwrap();

    // 构造模拟视频、NFO、海报、外挂中文字幕和 QNAP 缩略图噪音
    let movie_bytes = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_4K_REMUX_MOCK";
    fs::write(
        movie_sub.join("Inception.2010.2160p.REMUX.DV.TrueHD.7.1.mkv"),
        movie_bytes,
    )
    .unwrap();
    fs::write(
        movie_sub.join("movie.nfo"),
        r#"<movie>
          <title>盗梦空间</title>
          <originaltitle>Inception</originaltitle>
          <year>2010</year>
          <plot>造梦师潜入梦境窃取机密。</plot>
          <runtime>148</runtime>
          <uniqueid type="tmdb" default="true">27205</uniqueid>
          <genre>科幻</genre>
        </movie>"#,
    )
    .unwrap();
    fs::write(movie_sub.join("poster.jpg"), b"\xff\xd8\xff\xe0MOCKJPEG").unwrap();
    let srt_content = "1\n00:00:01,000 --> 00:00:04,000\n你好，Infuse！\n";
    fs::write(
        movie_sub.join("Inception.2010.2160p.REMUX.DV.TrueHD.7.1.zh.srt"),
        srt_content,
    )
    .unwrap();
    fs::write(qnap_thumb.join("junk.mkv"), b"junk").unwrap();

    // 构造两集剧集
    fs::write(
        show_dir.join("tvshow.nfo"),
        r#"<tvshow><title>人生切割术</title><year>2022</year><uniqueid type="tmdb">95396</uniqueid></tvshow>"#,
    )
    .unwrap();
    fs::write(season_dir.join("Severance.S01E01.1080p.mkv"), b"EPISODE_ONE_BYTES").unwrap();
    fs::write(season_dir.join("Severance.S01E02.1080p.mkv"), b"EPISODE_TWO_BYTES").unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let app = build_app(AppState::new(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths),
        db,
    ));

    // 1. /healthz 与 /System/Info/Public
    let (st, _, pub_info) = send_json(
        &app,
        Request::get("/System/Info/Public").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub_info["ServerName"], "QnapMediaHub");
    assert_eq!(pub_info["StartupWizardCompleted"], true);

    // 2. Infuse 登录获取 Token
    let auth_body = json!({ "Username": "admin", "Pw": "test_admin_pw" }).to_string();
    let (st, _, auth_res) = send_json(
        &app,
        Request::post("/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                "x-emby-authorization",
                r#"MediaBrowser Client="Infuse-Direct", Version="8.0", Device="AppleTV", DeviceId="test-tv""#,
            )
            .body(Body::from(auth_body))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = auth_res["AccessToken"].as_str().unwrap().to_string();
    let user_id = auth_res["User"]["Id"].as_str().unwrap().to_string();

    // 3. 添加电影库 & 剧集库并执行扫描
    for (name, ctype, path) in [
        ("电影", "movies", movies_dir.to_string_lossy().to_string()),
        ("剧集", "tvshows", tv_dir.to_string_lossy().to_string()),
    ] {
        let (st, _, _) = send_json(
            &app,
            Request::post("/api/admin/libraries")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-emby-token", &token)
                .body(Body::from(
                    json!({ "name": name, "collection_type": ctype, "paths": [path], "prefer_nfo": true })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let (st, _, job) = send_json(
        &app,
        Request::post("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // 1 个电影 + 2 集剧集，.@__thumb 中的噪音被忽略
    assert_eq!(job["processed_files"], 3);

    // 4. Views / GroupingOptions / Plugins / Emby 前缀认证
    let (st, _, views) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Views"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(views["TotalRecordCount"], 2);

    let (st, _, grp_opts) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/GroupingOptions"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(grp_opts.as_array().unwrap().len(), 2);

    let (st, _, plugins) = send_json(
        &app,
        Request::get("/Plugins")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(plugins, json!([]));

    let (st, _, emby_auth) = send_json(
        &app,
        Request::post("/emby/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "Username": "admin", "Pw": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(emby_auth["AccessToken"].as_str().is_some_and(|t| !t.is_empty()));

    // 5. 查询电影条目并核对 NFO 元数据
    let (st, _, movies) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items?IncludeItemTypes=Movie&Recursive=true&Fields=MediaSources,Overview"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(movies["TotalRecordCount"], 1);
    let movie = &movies["Items"][0];
    let movie_id = movie["Id"].as_str().unwrap().to_string();
    assert_eq!(movie["Name"], "盗梦空间");
    assert_eq!(movie["ProductionYear"], 2010);
    assert_eq!(movie["ProviderIds"]["Tmdb"], "27205");

    // 6. 本地海报读取
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Items/{movie_id}/Images/Primary"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key(header::ETAG));
    assert_eq!(collect_bytes(resp.into_body()).await, b"\xff\xd8\xff\xe0MOCKJPEG");

    // 7. PlaybackInfo 强制 Direct Play + 外挂字幕
    let (st, _, pb) = send_json(
        &app,
        Request::post(format!("/Items/{movie_id}/PlaybackInfo"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ms = &pb["MediaSources"][0];
    assert_eq!(ms["SupportsDirectPlay"], true);
    assert_eq!(ms["SupportsTranscoding"], false);
    let sub_stream = ms["MediaStreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["Type"] == "Subtitle")
        .expect("应发现外挂中文字幕");
    assert_eq!(sub_stream["Language"], "zho");
    let sub_url = sub_stream["DeliveryUrl"].as_str().unwrap().to_string();

    // 8. HTTP Range 206 流式读取与 416 越界检查
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{movie_id}/stream?static=true"))
                .header("x-emby-token", &token)
                .header(header::RANGE, "bytes=0-15")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get(header::CONTENT_RANGE).unwrap().to_str().unwrap(),
        format!("bytes 0-15/{}", movie_bytes.len())
    );
    assert_eq!(collect_bytes(resp.into_body()).await, &movie_bytes[..16]);

    let resp_416 = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{movie_id}/stream"))
                .header("x-emby-token", &token)
                .header(header::RANGE, "bytes=9999-10050")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_416.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // 9. 外挂字幕直连读取
    let sub_resp = app
        .clone()
        .oneshot(
            Request::get(format!("{sub_url}?api_key={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sub_resp.status(), StatusCode::OK);
    assert_eq!(
        String::from_utf8(collect_bytes(sub_resp.into_body()).await).unwrap(),
        srt_content
    );

    // 10. 播放进度上报与 Resume
    let resp_prog = app
        .clone()
        .oneshot(
            Request::post("/Sessions/Playing/Progress")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-emby-token", &token)
                .body(Body::from(
                    json!({ "ItemId": movie_id, "PositionTicks": 1_200_000_000_i64 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_prog.status(), StatusCode::NO_CONTENT);

    let (st, _, resume) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/Resume"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(resume["TotalRecordCount"], 1);
    assert_eq!(resume["Items"][0]["Id"], movie_id);

    // 11. 剧集季/集 + 标记第 1 集已看后检查 NextUp 为第 2 集
    let (st, _, series_list) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items?IncludeItemTypes=Series&Recursive=true"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_id = series_list["Items"][0]["Id"].as_str().unwrap().to_string();

    let (st, _, seasons) = send_json(
        &app,
        Request::get(format!("/Shows/{series_id}/Seasons"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seasons["TotalRecordCount"], 1);

    let (st, _, eps) = send_json(
        &app,
        Request::get(format!("/Shows/{series_id}/Episodes"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps["TotalRecordCount"], 2);
    let ep1_id = eps["Items"][0]["Id"].as_str().unwrap().to_string();
    let ep2_id = eps["Items"][1]["Id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/Users/{user_id}/PlayedItems/{ep1_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, next_up) = send_json(
        &app,
        Request::get("/Shows/NextUp")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(next_up["Items"][0]["Id"], ep2_id);

    // 13. Infuse 10.9+ 兼容性回归断言：动态 LocalAddress、新路由、大小写不敏感类型、Ids 与必需字段
    let (st, _, pub_info) = send_json(
        &app,
        Request::get("/System/Info/Public")
            .header(header::HOST, "192.168.1.100:8620")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub_info["LocalAddress"], "http://192.168.1.100:8620");

    let (st, _, uv) = send_json(
        &app,
        Request::get("/UserViews")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(uv["TotalRecordCount"].as_i64().unwrap() >= 2);

    let (st, _, latest) = send_json(
        &app,
        Request::get("/Items/Latest")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!latest.as_array().unwrap().is_empty());

    let (st, _, root_folder) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/Root"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(root_folder["Id"], "root");

    let (st, _, item_by_id) = send_json(
        &app,
        Request::get(format!("/Items/{movie_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(item_by_id["LocationType"], "FileSystem");
    assert_eq!(item_by_id["VideoType"], "VideoFile");
    assert!(!item_by_id["MediaSources"].as_array().unwrap().is_empty());

    // 小写 includeItemTypes + Ids 批量查询（不传 Fields=MediaSources 也须含 MediaSources）
    let (st, _, by_ids) = send_json(
        &app,
        Request::get(format!("/Items?includeItemTypes=movie&Ids={movie_id}&Recursive=true"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_ids["TotalRecordCount"], 1);
    let m_dto = &by_ids["Items"][0];
    assert_eq!(m_dto["Id"], movie_id);
    assert_eq!(m_dto["LocationType"], "FileSystem");
    assert_eq!(m_dto["VideoType"], "VideoFile");
    assert!(!m_dto["MediaSources"].as_array().unwrap().is_empty());
    if let Some(pd) = m_dto["PremiereDate"].as_str() {
        assert!(pd.contains("T00:00:00"), "PremiereDate 须为完整 ISO-8601: {pd}");
    }

    // 校验演职员头像路由与 Jellyfin People Id / PrimaryImageTag 输出
    let people_dir = data_dir.join("cache").join("images").join("people");
    fs::create_dir_all(&people_dir).unwrap();
    let mock_avatar = b"\xff\xd8\xff\xe0ACTOR_AVATAR_BYTES";
    fs::write(people_dir.join("p_0123456789abcdef.jpg"), mock_avatar).unwrap();

    let (st, _, _) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{movie_id}"))
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "people": [
                        {
                            "name": "莱昂纳多",
                            "role": "Cobb",
                            "person_type": "Actor",
                            "thumb": "/Images/People/p_0123456789abcdef.jpg"
                        }
                    ]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, detail_with_people) = send_json(
        &app,
        Request::get(format!("/Items/{movie_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let leo = &detail_with_people["People"][0];
    let expected_pid = qnap_media_hub::db::canonical_person_id("莱昂纳多");
    assert_eq!(leo["Name"], "莱昂纳多");
    assert_eq!(leo["Id"], expected_pid);
    assert_eq!(leo["PrimaryImageTag"], "p_0123456789abcdef");

    let avatar_resp_canonical = app
        .clone()
        .oneshot(
            Request::get(format!("/Items/{expected_pid}/Images/Primary"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(avatar_resp_canonical.status(), StatusCode::OK);
    assert_eq!(
        collect_bytes(avatar_resp_canonical.into_body()).await,
        mock_avatar
    );

    let avatar_resp = app
        .clone()
        .oneshot(
            Request::get("/Items/person_p_0123456789abcdef/Images/Primary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(avatar_resp.status(), StatusCode::OK);
    assert_eq!(collect_bytes(avatar_resp.into_body()).await, mock_avatar);

    // 校验 /api/admin/media?person=... 精确演职员筛选
    let (st, _, by_person) = send_json(
        &app,
        Request::get(format!(
            "/api/admin/media?person={}",
            urlencoding::encode("莱昂纳多")
        ))
        .header("x-emby-token", &token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_person["total"], 1);
    assert_eq!(by_person["items"][0]["id"], movie_id);

    let (st, _, by_person_miss) = send_json(
        &app,
        Request::get(format!(
            "/api/admin/media?person={}",
            urlencoding::encode("不存在的演员")
        ))
        .header("x-emby-token", &token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_person_miss["total"], 0);

    // 校验 /api/admin/activity 轻量活动摘要接口鉴权与字段
    let (st, _, _) = send_json(
        &app,
        Request::get("/api/admin/activity")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, activity) = send_json(
        &app,
        Request::get("/api/admin/activity")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(activity["server_name"].is_string());
    assert!(activity["active_sessions"].is_array());
    assert!(activity["running_jobs"].is_array());
    assert!(
        !activity["recent_jobs"].as_array().unwrap().is_empty(),
        "activity recent_jobs 应包含前序扫描记录"
    );
    assert!(activity["recent_alerts"].is_array());
    assert!(activity["error_alerts_count"].is_u64());
    assert!(activity["warn_alerts_count"].is_u64());

    // 校验 /api/admin/dictionaries 鉴权（未登录 401、管理员与普通用户均可读取 200）及关键字典结构
    let (st, _, _) = send_json(
        &app,
        Request::get("/api/admin/dictionaries")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, dicts) = send_json(
        &app,
        Request::get("/api/admin/dictionaries")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    for key in [
        "scrape_languages",
        "media_languages",
        "subtitle_search_languages",
        "countries",
        "library_types",
        "metadata_agents",
        "ratings_sources",
        "show_orderings",
        "subtitle_modes",
        "webhook_events",
        "log_levels",
        "alert_levels",
        "job_statuses",
        "languages",
    ] {
        assert!(
            dicts[key].as_array().map(|a| !a.is_empty()).unwrap_or(false),
            "dictionaries.{key} 应为非空数组"
        );
    }
    assert!(dicts["language_aliases"].is_object());
    assert!(dicts["defaults"].is_object());
    assert_eq!(dicts["defaults"]["scrape_language"], "zh-CN");
    assert_eq!(dicts["defaults"]["media_language"], "zh");

    // 创建普通用户，验证非管理员也可访问字典接口
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/users")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "username": "dict_viewer",
                    "password": "viewer_pass_123",
                    "is_admin": false,
                    "library_ids": []
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _, viewer_login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "dict_viewer", "password": "viewer_pass_123" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let viewer_token = viewer_login["token"].as_str().unwrap().to_string();

    let (st, _, viewer_dicts) = send_json(
        &app,
        Request::get("/api/admin/dictionaries")
            .header("x-emby-token", &viewer_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(viewer_dicts["defaults"]["country"], "CN");

    // 校验 settings 与账户偏好的字典归一化（zh_cn / cn / RT / tvdbdvd / eng）
    let (st, _, cur_settings) = send_json(
        &app,
        Request::get("/api/admin/settings")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut patched = cur_settings.clone();
    patched["language"] = json!("zh_cn");
    patched["plex_metadata_country"] = json!("cn");
    patched["plex_ratings_source"] = json!("RT");
    patched["plex_show_ordering"] = json!("tvdbdvd");
    patched["default_audio_language"] = json!("eng");
    patched["default_subtitle_language"] = json!("zho");
    let (st, _, saved_settings) = send_json(
        &app,
        Request::put("/api/admin/settings")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(patched.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_settings["language"], "zh-CN");
    assert_eq!(saved_settings["plex_metadata_country"], "CN");
    assert_eq!(saved_settings["plex_ratings_source"], "rottentomatoes");
    assert_eq!(saved_settings["plex_show_ordering"], "tvdbDvd");
    assert_eq!(saved_settings["default_audio_language"], "en");
    assert_eq!(saved_settings["default_subtitle_language"], "zh");

    let (st, _, saved_prefs) = send_json(
        &app,
        Request::put("/api/admin/account/preferences")
            .header("x-emby-token", &viewer_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "preferred_audio_language": "jpn",
                    "preferred_subtitle_language": "zh_cn",
                    "subtitle_mode": 5
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_prefs["preferred_audio_language"], "ja");
    assert_eq!(saved_prefs["preferred_subtitle_language"], "zh-CN");
    assert_eq!(saved_prefs["subtitle_mode"], 2);
}

#[tokio::test]
async fn library_add_and_update_auto_scrape_reports_activity() {
    let tmp = TempDir::new().unwrap();
    let media_dir_a = tmp.path().join("movies_a");
    let media_dir_b = tmp.path().join("movies_b");
    fs::create_dir_all(&media_dir_a).unwrap();
    fs::create_dir_all(&media_dir_b).unwrap();
    fs::write(media_dir_a.join("Inception (2010).mp4"), b"dummy-a1").unwrap();
    fs::write(media_dir_a.join("Interstellar (2014).mp4"), b"dummy-a2").unwrap();
    fs::write(media_dir_b.join("Memento (2000).mp4"), b"dummy-b1").unwrap();

    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(Arc::new(cfg), Arc::new(paths), db);
    let app = build_app(state);

    // 登录管理员
    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    // 添加媒体库并启用 auto_scan（agent=local 避免外网刮削波动）
    let (st, _, created) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "自动刮削电影",
                    "collection_type": "movies",
                    "paths": [media_dir_a.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_id = created["id"].as_str().unwrap().to_string();

    // 立即检查 /api/admin/activity 应已能看到任务记录（运行中或已完成）
    let (st, _, act0) = send_json(
        &app,
        Request::get("/api/admin/activity")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let seen_immediately = act0["running_jobs"]
        .as_array()
        .unwrap()
        .iter()
        .chain(act0["recent_jobs"].as_array().unwrap().iter())
        .any(|j| j["library_id"].as_str() == Some(lib_id.as_str()));
    assert!(seen_immediately, "创建媒体库后应立即在活动接口中可见自动扫描任务");

    // 轮询等待首次自动扫描完成
    let mut first_done = None;
    for _ in 0..50 {
        let (st, _, act) = send_json(
            &app,
            Request::get("/api/admin/activity")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if let Some(job) = act["recent_jobs"].as_array().unwrap().iter().find(|j| {
            j["library_id"].as_str() == Some(lib_id.as_str())
                && j["status"].as_str() == Some("completed")
        }) {
            first_done = Some(job.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let first_done = first_done.expect("首次自动扫描刮削应在超时前完成");
    assert_eq!(first_done["library_name"], "自动刮削电影");
    assert_eq!(first_done["total_files"], 2);
    assert_eq!(first_done["processed_files"], 2);

    // 更新媒体库新增目录并触发自动重新扫描
    let (st, _, _) = send_json(
        &app,
        Request::put(format!("/api/admin/libraries/{lib_id}"))
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "自动刮削电影",
                    "paths": [
                        media_dir_a.to_string_lossy(),
                        media_dir_b.to_string_lossy()
                    ],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let first_job_id = first_done["id"].as_i64().unwrap();
    let mut second_done = None;
    for _ in 0..50 {
        let (st, _, act) = send_json(
            &app,
            Request::get("/api/admin/activity")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if let Some(job) = act["recent_jobs"].as_array().unwrap().iter().find(|j| {
            j["library_id"].as_str() == Some(lib_id.as_str())
                && j["id"].as_i64().unwrap_or(0) > first_job_id
                && j["status"].as_str() == Some("completed")
        }) {
            second_done = Some(job.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let second_done = second_done.expect("更新媒体库目录后应自动完成二次扫描刮削");
    assert_eq!(second_done["library_name"], "自动刮削电影");
    assert_eq!(second_done["total_files"], 3);
    assert_eq!(second_done["processed_files"], 3);
}

#[tokio::test]
async fn file_deletion_and_media_mutations_sync_library_and_emit_events() {
    let tmp = TempDir::new().unwrap();
    let movie_dir = tmp.path().join("movies");
    let tv_dir = tmp.path().join("tv");
    let show_dir = tv_dir.join("Demo Show").join("Season 01");
    fs::create_dir_all(&movie_dir).unwrap();
    fs::create_dir_all(&show_dir).unwrap();

    let movie_file = movie_dir.join("Sample Movie (2022).mp4");
    let ep1_file = show_dir.join("Demo.Show.S01E01.mp4");
    let ep2_file = show_dir.join("Demo.Show.S01E02.mp4");
    fs::write(&movie_file, b"movie-bytes").unwrap();
    fs::write(&ep1_file, b"ep1-bytes").unwrap();
    fs::write(&ep2_file, b"ep2-bytes").unwrap();

    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(Arc::new(cfg), Arc::new(paths), db);
    let mut rx = state.events.subscribe();
    let app = build_app(state);

    // 登录管理员
    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    // 关闭自动清空回收站，验证软删除同样隐藏空 Series/Season
    let (st, _, mut settings) = send_json(
        &app,
        Request::get("/api/admin/settings")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    settings["auto_empty_trash"] = json!(false);
    let (st, _, _) = send_json(
        &app,
        Request::put("/api/admin/settings")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(settings.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 创建电影库与剧集库
    let (st, _, mov_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "测试电影",
                    "collection_type": "movies",
                    "paths": [movie_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mov_lib_id = mov_lib["id"].as_str().unwrap().to_string();

    let (st, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "测试剧集",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    // 首次扫描
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, media1) = send_json(
        &app,
        Request::get("/api/admin/media?types=Movie,Series&limit=50")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(media1["items"].as_array().unwrap().len(), 2);

    // 删除磁盘文件后再次扫描（auto_empty_trash=false），Movie 与空 Series 都应从媒体列表隐藏
    fs::remove_file(&movie_file).unwrap();
    fs::remove_file(&ep1_file).unwrap();
    fs::remove_file(&ep2_file).unwrap();
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, media2) = send_json(
        &app,
        Request::get("/api/admin/media?types=Movie,Series&limit=50")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        media2["items"].as_array().unwrap().len(),
        0,
        "删除全部文件后 Movie 与空 Series 均应被软删除隐藏"
    );

    // 恢复一集文件并重扫剧集库，Series 应自动重新出现
    fs::write(&ep1_file, b"ep1-bytes-restored").unwrap();
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, media3) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Series&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_items = media3["items"].as_array().unwrap();
    assert_eq!(series_items.len(), 1, "恢复剧集文件后 Series 应自动重新显示");
    let series_id = series_items[0]["id"].as_str().unwrap().to_string();

    // 清空历史事件，校验编辑与删除媒体会推送 MediaChanged 事件
    while rx.try_recv().is_ok() {}
    let (st, _, _) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{series_id}"))
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "title": "演示剧集" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let mut saw_updated = false;
    while let Ok(ev) = rx.try_recv() {
        if let qnap_media_hub::core::events::ServerEvent::MediaChanged {
            library_id,
            item_id,
            reason,
        } = ev
        {
            if library_id.as_deref() == Some(tv_lib_id.as_str())
                && item_id.as_deref() == Some(series_id.as_str())
                && reason == "updated"
            {
                saw_updated = true;
            }
        }
    }
    assert!(saw_updated, "编辑媒体后应广播 MediaChanged(updated)");

    let (st, _, _) = send_json(
        &app,
        Request::delete(format!("/api/admin/media/{series_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let mut saw_deleted = false;
    while let Ok(ev) = rx.try_recv() {
        if let qnap_media_hub::core::events::ServerEvent::MediaChanged {
            library_id,
            item_id,
            reason,
        } = ev
        {
            if library_id.as_deref() == Some(tv_lib_id.as_str())
                && item_id.as_deref() == Some(series_id.as_str())
                && reason == "deleted"
            {
                saw_deleted = true;
            }
        }
    }
    assert!(saw_deleted, "删除媒体后应广播 MediaChanged(deleted)");

    let _ = mov_lib_id;
}

#[tokio::test]
async fn scattered_folders_unify_series_and_movies_and_deduplicate_legacy_rows() {
    let tmp = TempDir::new().unwrap();
    let tv_dir = tmp.path().join("tv");
    let movies_dir = tmp.path().join("movies");

    // 1. 同一剧集「谷雨」分散在 4 个不同文件夹（其中 3 个带 tmdb_id，1 个仅带标题+年份；且 E01 双版本）
    let p1 = tv_dir.join("谷雨.Part1 (2026)");
    let p2 = tv_dir.join("谷雨.Part2 (2026)");
    let p3 = tv_dir.join("谷雨.Part3 (2026)");
    let p4 = tv_dir.join("谷雨.Extra (2026)");
    for d in [&p1, &p2, &p3, &p4] {
        fs::create_dir_all(d).unwrap();
    }
    let nfo_with_id = r#"<tvshow><title>谷雨</title><year>2026</year><uniqueid type="tmdb">998877</uniqueid></tvshow>"#;
    let nfo_no_id = r#"<tvshow><title>谷雨</title><year>2026</year></tvshow>"#;
    fs::write(p1.join("tvshow.nfo"), nfo_with_id).unwrap();
    fs::write(p2.join("tvshow.nfo"), nfo_with_id).unwrap();
    fs::write(p3.join("tvshow.nfo"), nfo_with_id).unwrap();
    fs::write(p4.join("tvshow.nfo"), nfo_no_id).unwrap();
    fs::write(p1.join("谷雨.S01E01.mp4"), b"ep1-v1").unwrap();
    fs::write(p1.join("谷雨.S01E02.mp4"), b"ep2").unwrap();
    fs::write(p2.join("谷雨.S01E03.mp4"), b"ep3").unwrap();
    fs::write(p2.join("谷雨.S01E01.2160p.mp4"), b"ep1-v2").unwrap();
    fs::write(p3.join("谷雨.S01E04.mp4"), b"ep4").unwrap();
    fs::write(p4.join("谷雨.S01E05.mp4"), b"ep5").unwrap();

    // 2. 同一电影分散在 2 个不同文件夹
    let m_dir_a = movies_dir.join("FolderA").join("Inception (2010)");
    let m_dir_b = movies_dir.join("FolderB").join("Inception.2010.2160p");
    fs::create_dir_all(&m_dir_a).unwrap();
    fs::create_dir_all(&m_dir_b).unwrap();
    fs::write(m_dir_a.join("Inception.2010.1080p.mp4"), b"mov-1080").unwrap();
    fs::write(m_dir_b.join("Inception.2010.2160p.mp4"), b"mov-2160").unwrap();

    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(Arc::new(cfg), Arc::new(paths), db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "电视剧",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    let (st, _, mov_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "电影",
                    "collection_type": "movies",
                    "paths": [movies_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let mov_lib_id = mov_lib["id"].as_str().unwrap().to_string();

    // 全量扫描
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/scan")
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 校验剧集只有一个入口「谷雨」、1 个 Season、5 集、且 E01 聚合了 2 个文件
    let (st, _, series_res) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Series&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_items = series_res["items"].as_array().unwrap();
    assert_eq!(series_items.len(), 1, "分散在 4 个目录的「谷雨」应合并为唯一 Series 入口");
    let series_id = series_items[0]["id"].as_str().unwrap().to_string();

    let (st, _, season_res) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Season&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(season_res["items"].as_array().unwrap().len(), 1, "应仅存在 1 个 Season 1");

    let (st, _, ep_res) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Episode&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let eps = ep_res["items"].as_array().unwrap();
    assert_eq!(eps.len(), 5, "E01..E05 应共 5 条 Episode 记录（双版本 E01 合并）");
    let e01 = eps
        .iter()
        .find(|e| e["episode_number"] == 1)
        .expect("应存在第 1 集");
    assert_eq!(e01["file_count"], 2, "不同目录的第 1 集文件应聚合到同一条目");

    // 校验电影只有一个入口「Inception」且包含 2 个文件
    let (st, _, mov_res) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={mov_lib_id}&types=Movie&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let movies = mov_res["items"].as_array().unwrap();
    assert_eq!(movies.len(), 1, "分散在 2 个目录的 Inception 应合并为唯一 Movie 入口");
    assert_eq!(movies[0]["file_count"], 2);
    let movie_id = movies[0]["id"].as_str().unwrap().to_string();

    // 3. 模拟历史遗留重复 Series（直接写入 DB），执行 deduplicate_all_libraries 应自动合并
    let now = qnap_media_hub::db::now_iso();
    let legacy_series_id = "legacy-dup-guyu".to_string();
    let legacy_season_id = "legacy-dup-guyu-s1".to_string();
    let legacy_ep_id = "legacy-dup-guyu-e6".to_string();
    let make_item = |id: String, parent_id: Option<String>, sid: Option<String>, itype: &str, title: &str, sn: Option<i32>, en: Option<i32>, tmdb: Option<String>| {
        qnap_media_hub::db::MediaItemRecord {
            id,
            library_id: tv_lib_id.clone(),
            parent_id,
            series_id: sid,
            item_type: itype.to_string(),
            title: title.to_string(),
            original_title: None,
            sort_title: title.to_ascii_lowercase(),
            year: if itype == "Series" { Some(2026) } else { None },
            overview: None,
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: sn,
            episode_number: en,
            tmdb_id: tmdb,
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
        }
    };
    db.upsert_media_item(&make_item(
        legacy_series_id.clone(),
        Some(tv_lib_id.clone()),
        None,
        "Series",
        "谷雨",
        None,
        None,
        Some("998877".to_string()),
    ))
    .unwrap();
    db.upsert_media_item(&make_item(
        legacy_season_id.clone(),
        Some(legacy_series_id.clone()),
        Some(legacy_series_id.clone()),
        "Season",
        "第 1 季",
        Some(1),
        None,
        None,
    ))
    .unwrap();
    db.upsert_media_item(&make_item(
        legacy_ep_id.clone(),
        Some(legacy_season_id),
        Some(legacy_series_id),
        "Episode",
        "第 6 集",
        Some(1),
        Some(6),
        None,
    ))
    .unwrap();
    let merged_cnt = db.deduplicate_all_libraries().unwrap();
    assert!(merged_cnt >= 1, "历史重复 Series 应被自动合并");

    let (st, _, series_after) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Series&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(series_after["items"].as_array().unwrap().len(), 1);
    assert_eq!(series_after["items"][0]["id"], series_id);

    let (st, _, eps_after) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Episode&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eps_after["items"].as_array().unwrap().len(), 6, "历史重复剧集的 E06 应合并到主剧集下");

    // 4. 手动 Split Apart 后重新扫描，不应被自动再次合并
    let (st, _, split_res) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{movie_id}/split"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(split_res["created"].as_array().unwrap().len(), 1);

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{mov_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, mov_after_split) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={mov_lib_id}&types=Movie&limit=50"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        mov_after_split["items"].as_array().unwrap().len(),
        2,
        "手动拆分 (split_apart) 后的条目重扫后应保持独立，不被自动重新合并"
    );
}

#[tokio::test]
async fn seasons_are_named_and_ordered_in_chinese_with_specials_last() {
    let tmp = tempfile::tempdir().unwrap();
    let tv_dir = tmp.path().join("tv");
    let show_dir = tv_dir.join("Demon Slayer (2019)");
    fs::create_dir_all(&show_dir).unwrap();
    fs::write(show_dir.join("Demon.Slayer.S00E01.mp4"), b"sp1").unwrap();
    fs::write(show_dir.join("Demon.Slayer.S01E01.mp4"), b"s1e1").unwrap();
    fs::write(show_dir.join("Demon.Slayer.S02E01.mp4"), b"s2e1").unwrap();
    fs::write(show_dir.join("Demon.Slayer.S10E01.mp4"), b"s10e1").unwrap();

    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(Arc::new(cfg), Arc::new(paths), db);
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, series_list) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Series"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_id = series_list["items"][0]["id"].as_str().unwrap().to_string();

    let (st, _, detail) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{series_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let admin_titles: Vec<&str> = detail["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["season"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(admin_titles, vec!["第一季", "第二季", "第十季", "特别篇"]);

    let (st, _, jf_seasons) = send_json(
        &app,
        Request::get(format!("/Shows/{series_id}/Seasons"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let jf_titles: Vec<&str> = jf_seasons["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["Name"].as_str().unwrap())
        .collect();
    assert_eq!(jf_titles, vec!["第一季", "第二季", "第十季", "特别篇"]);
}

#[tokio::test]
async fn job_pause_resume_and_stop_controls_preserve_unscanned_files() {
    let tmp = tempfile::tempdir().unwrap();
    let tv_dir = tmp.path().join("tv");
    let show_dir = tv_dir.join("KeepMeShow (2025)");
    fs::create_dir_all(&show_dir).unwrap();
    let keep_file = show_dir.join("KeepMeShow.S01E01.mp4");
    fs::write(&keep_file, b"keep-video-1").unwrap();

    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db.clone());
    let events = state.events.clone();
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "剧集",
                    "collection_type": "tvshows",
                    "paths": [tv_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    // 先完成一次完整扫描，确保已有 E01 记录在库
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 删除磁盘文件后再模拟启动被暂停的扫描任务，验证中途停止不会误删/回收站标记未遍历记录
    fs::remove_file(&keep_file).unwrap();
    let job_id = db.create_scan_job(Some(&tv_lib_id)).unwrap();
    let job_key = format!("scan-{job_id}");

    let db_bg = db.clone();
    let paths_bg = paths.clone();
    let events_bg = events.clone();
    let lib_bg = tv_lib_id.clone();
    let scan_task = tokio::spawn(async move {
        qnap_media_hub::core::scanner::run_library_scan_job(
            &db_bg,
            &paths_bg,
            &lib_bg,
            job_id,
            None,
            Some(&events_bg),
        )
        .await
    });

    // 等待控制句柄注册后测试 pause -> resume -> pause -> stop
    let mut paused_ok = false;
    for _ in 0..40 {
        let (st, _, body) = send_json(
            &app,
            Request::post(format!("/api/admin/jobs/{job_key}/pause"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        if st == StatusCode::OK {
            assert_eq!(body["job"]["status"], json!("paused"));
            paused_ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(paused_ok || scan_task.is_finished(), "应能成功暂停任务或任务已快速完成");

    if paused_ok {
        let (st, _, jobs_resp) = send_json(
            &app,
            Request::get("/api/admin/jobs")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let row = jobs_resp["scan_jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == json!(job_id))
            .unwrap();
        assert_eq!(row["status"], json!("paused"));
        assert_eq!(row["job_id"], json!(job_key));

        let (st, _, act_resp) = send_json(
            &app,
            Request::get("/api/admin/activity")
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(act_resp["running_jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["job_id"] == json!(job_key) && j["status"] == json!("paused")));

        let (st, _, stop_resp) = send_json(
            &app,
            Request::post(format!("/api/admin/jobs/{job_key}/stop"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(stop_resp["status"], json!("stopped"));

        let rec = scan_task.await.unwrap().unwrap();
        assert_eq!(rec.status, "stopped");

        // 未被扫描到的 E01 记录应完整保留且未进回收站
        let (st, _, eps_resp) = send_json(
            &app,
            Request::get(format!("/api/admin/media?library_id={tv_lib_id}&types=Episode"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(eps_resp["items"].as_array().unwrap().len(), 1);
    } else {
        let _ = scan_task.await;
    }

    // 历史残留无内存句柄的 running 任务也可通过 stop API 兜底止损
    let stale_id = db.create_scan_job(Some(&tv_lib_id)).unwrap();
    let stale_key = format!("scan-{stale_id}");
    let (st, _, stop_stale) = send_json(
        &app,
        Request::post(format!("/api/admin/jobs/{stale_key}/stop"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stop_stale["status"], json!("stopped"));
    assert_eq!(db.get_scan_job(stale_id).unwrap().unwrap().status, "stopped");

    // 补充通过独立任务验证 pause -> resume -> completed 状态切换
    let manual_id = db.create_scan_job(Some(&tv_lib_id)).unwrap();
    let manual_key = format!("scan-{manual_id}");
    let _g = events.register_job_control(&manual_key);
    let (st, _, p_resp) = send_json(
        &app,
        Request::post(format!("/api/admin/jobs/{manual_key}/pause"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p_resp["job"]["status"], json!("paused"));

    let (st, _, r_resp) = send_json(
        &app,
        Request::post(format!("/api/admin/jobs/{manual_key}/resume"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r_resp["job"]["status"], json!("running"));
    assert_eq!(db.get_scan_job(manual_id).unwrap().unwrap().status, "running");
}

#[tokio::test]
async fn tv_incremental_scan_skips_unchanged_episodes_and_deduplicates_concurrent_scans() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use axum::{routing::any, Router};

    let mock_hits = Arc::new(AtomicUsize::new(0));
    let hits_for_route = mock_hits.clone();
    let mock_app = Router::new().fallback(any(move || {
        let hits = hits_for_route.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (StatusCode::NOT_FOUND, "not found")
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_url = format!("http://{mock_addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let tmp = TempDir::new().unwrap();
    let anime_dir = tmp.path().join("anime");
    let show_dir = anime_dir.join("Demon Slayer (2019)").join("Season 01");
    fs::create_dir_all(&show_dir).unwrap();
    let ep_file = show_dir.join("Demon.Slayer.S01E01.mkv");
    fs::write(&ep_file, b"anime-ep1-bytes").unwrap();

    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(cfg, paths.clone(), db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    // 先以 localmedia 创建动漫库并扫描，确保 Episode 无在线 ID、仅在父 Series 上写入 plex_guid
    let (st, _, tv_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "collection_type": "tvshows",
                    "paths": [anime_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let tv_lib_id = tv_lib["id"].as_str().unwrap().to_string();

    let (st, _, first_scan) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(first_scan["status"], json!("completed"));

    // 为父级 Series 写入 plex_guid 与正常中文标题，模拟真实已刮削动漫库（Episode 自身无在线 ID）
    let (series_id, ep_id, ep_updated_before) = {
        let conn = rusqlite::Connection::open(&paths.db_path).unwrap();
        let series_id: String = conn
            .query_row(
                "SELECT id FROM media_items WHERE library_id = ?1 AND item_type = 'Series' LIMIT 1",
                [&tv_lib_id],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE media_items SET title = '鬼灭之刃', plex_guid = 'plex://show/demo-anime' WHERE id = ?1",
            [&series_id],
        )
        .unwrap();
        let (ep_id, ep_updated): (String, String) = conn
            .query_row(
                "SELECT id, updated_at FROM media_items WHERE library_id = ?1 AND item_type = 'Episode' LIMIT 1",
                [&tv_lib_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        conn.execute(
            "UPDATE media_items SET title = '残酷', plex_guid = NULL, tmdb_id = NULL, imdb_id = NULL WHERE id = ?1",
            [&ep_id],
        )
        .unwrap();
        (series_id, ep_id, ep_updated)
    };
    let _ = series_id;

    // 1) 校验扫描状态查询已从父 Series 继承 has_online_id
    let states = db.list_library_file_scan_states(&tv_lib_id).unwrap();
    let ep_state = states
        .get(ep_file.to_string_lossy().as_ref())
        .expect("episode scan state should exist");
    assert!(
        ep_state.has_online_id,
        "episode scan state should inherit online id from parent series"
    );

    // 2) 切换为在线 Plex 代理（指向本地计数的 mock 服务），二次增量扫描必须直接跳过未变更集
    let mut settings = db.get_settings().unwrap();
    settings.plex_metadata_enabled = true;
    settings.plex_metadata_url = mock_url.clone();
    db.save_settings(&settings).unwrap();

    let (st, _, _) = send_json(
        &app,
        Request::put(format!("/api/admin/libraries/{tv_lib_id}"))
            .header("x-emby-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "paths": [anime_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.series",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, second_scan) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(second_scan["status"], json!("completed"));
    assert_eq!(
        mock_hits.load(Ordering::SeqCst),
        0,
        "unchanged episode must be skipped without hitting online metadata server"
    );
    let ep_updated_after: String = {
        let conn = rusqlite::Connection::open(&paths.db_path).unwrap();
        conn.query_row(
            "SELECT updated_at FROM media_items WHERE id = ?1",
            [&ep_id],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        ep_updated_after, ep_updated_before,
        "skipped episode updated_at should remain unchanged"
    );

    // 3) 同一媒体库已有扫描占位时，再次触发扫描应复用既有任务且不新增 scan_jobs 行
    let before_count = db.list_recent_scan_jobs(50).unwrap().len();
    let existing_job_id = db.create_scan_job(Some(&tv_lib_id)).unwrap();
    let guard = qnap_media_hub::core::scanner::try_reserve_library_scan(&paths, &tv_lib_id)
        .expect("should reserve library scan");
    guard.set_job_id(existing_job_id);

    let (st, _, dup_scan) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{tv_lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dup_scan["id"], json!(existing_job_id));
    let after_count = db.list_recent_scan_jobs(50).unwrap().len();
    assert_eq!(
        after_count,
        before_count + 1,
        "duplicate scan request must not insert another scan_jobs row"
    );
    drop(guard);
    let _ = db.finish_scan_job(existing_job_id, "stopped", 0, 0, 0, 0, Some("test cleanup"));

    qnap_media_hub::core::plex_agent::PlexAgentClient::reset_provider_state(&mock_url);
}

#[tokio::test]
async fn jellyfin_downloaded_external_subtitles_work_for_infuse_direct() {
    let tmp = TempDir::new().unwrap();
    let anime_dir = tmp.path().join("media").join("Anime");
    let season_dir = anime_dir.join("强殖装甲凯普").join("Season 01");
    fs::create_dir_all(&season_dir).unwrap();

    let ep_video = season_dir.join("Guyver.S01E01.mp4");
    fs::write(&ep_video, b"MOCK_MP4_DATA_GUYVER_EP01").unwrap();

    // 另一部条目用于跨条目隔离校验
    let other_dir = anime_dir.join("其他动漫").join("Season 01");
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(other_dir.join("Other.S01E01.mp4"), b"MOCK_MP4_OTHER").unwrap();

    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(cfg, paths.clone(), db.clone());
    let app = build_app(state);

    let (st, _, jf_auth) = send_json(
        &app,
        Request::post("/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "Username": "admin", "Pw": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = jf_auth["AccessToken"].as_str().unwrap().to_string();
    let user_id = jf_auth["User"]["Id"].as_str().unwrap().to_string();

    let (st, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "collection_type": "tvshows",
                    "paths": [anime_dir.to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_id = lib["id"].as_str().unwrap().to_string();

    let (st, _, scan_res) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(scan_res["status"], "completed");

    // 定位目标剧集与单集，以及另一个单集用于隔离测试
    let (series_id, ep_id, file_id, other_ep_id) = {
        let conn = rusqlite::Connection::open(&paths.db_path).unwrap();
        let (ep_id, series_id, file_id): (String, String, String) = conn
            .query_row(
                "SELECT mi.id, mi.series_id, mf.id
                 FROM media_items mi
                 JOIN media_files mf ON mf.item_id = mi.id
                 WHERE mf.path LIKE '%Guyver.S01E01.mp4%' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let other_ep_id: String = conn
            .query_row(
                "SELECT mi.id
                 FROM media_items mi
                 JOIN media_files mf ON mf.item_id = mi.id
                 WHERE mf.path LIKE '%Other.S01E01.mp4%' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (series_id, ep_id, file_id, other_ep_id)
    };

    let updated_before: String = db.get_media_item(&ep_id).unwrap().unwrap().updated_at;
    let ssa_content = "\u{feff}[Script Info]\nTitle: Guyver\n[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: Marked=0,0:00:01.20,0:00:04.80,Default,,0,0,0,,{\\an8\\b1}惊人的强殖装甲\\N凯普降临\n";
    let ssa_path = season_dir.join("Guyver.S01E01.zh-CN.ssa");
    fs::write(&ssa_path, ssa_content).unwrap();

    // 模拟在线下载入库（language 存 "zh-CN"，sub_index=0 自动分配 >=100）
    let created = db
        .insert_external_subtitle(
            &file_id,
            &qnap_media_hub::db::ExternalSubtitleRecord {
                sub_index: 0,
                path: ssa_path.to_string_lossy().to_string(),
                format: "ssa".into(),
                language: Some("zh-CN".into()),
                title: Some("射手精确匹配字幕 #1".into()),
                is_forced: false,
                is_default: true,
                size: ssa_content.len() as i64,
                mtime_ms: 1700000000000,
            },
        )
        .unwrap();
    assert_eq!(created.sub_index, 100);

    let updated_after: String = db.get_media_item(&ep_id).unwrap().unwrap().updated_at;
    assert_ne!(
        updated_after, updated_before,
        "inserting external subtitle should refresh media_items.updated_at"
    );

    let expected_url = format!("/Videos/{ep_id}/{file_id}/Subtitles/100/0/Stream.ssa");

    // 校验 4 个 Jellyfin 元数据/播放信息入口
    let check_sub_dto = |streams: &[Value], ctx: &str| {
        let sub = streams
            .iter()
            .find(|s| s["Type"] == "Subtitle")
            .unwrap_or_else(|| panic!("{ctx}: missing Subtitle stream"));
        assert_eq!(sub["Codec"], "ssa", "{ctx}: codec");
        assert_eq!(sub["Language"], "zho", "{ctx}: language ISO-639-2");
        assert_eq!(sub["IsExternal"], true, "{ctx}: IsExternal");
        assert_eq!(sub["IsExternalUrl"], false, "{ctx}: IsExternalUrl");
        assert_eq!(sub["IsHearingImpaired"], false, "{ctx}: IsHearingImpaired");
        assert_eq!(sub["DeliveryMethod"], "External", "{ctx}: DeliveryMethod");
        assert_eq!(sub["DeliveryUrl"], expected_url, "{ctx}: DeliveryUrl");
        assert_eq!(sub["IsDefault"], true, "{ctx}: IsDefault");
        assert!(
            sub["DisplayTitle"]
                .as_str()
                .is_some_and(|t| t.contains("简体中文") && t.contains("射手精确匹配字幕")),
            "{ctx}: DisplayTitle={}",
            sub["DisplayTitle"]
        );
    };

    let (st, _, detail) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/{ep_id}"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["HasSubtitles"], true);
    check_sub_dto(detail["MediaStreams"].as_array().unwrap(), "item detail top-level");
    check_sub_dto(
        detail["MediaSources"][0]["MediaStreams"].as_array().unwrap(),
        "item detail media source",
    );
    assert_eq!(detail["MediaSources"][0]["DefaultSubtitleStreamIndex"], 100);
    assert!(detail["MediaSources"][0]["ETag"].as_str().is_some_and(|s| !s.is_empty()));

    let (st, _, eps) = send_json(
        &app,
        Request::get(format!("/Shows/{series_id}/Episodes"))
            .header("x-emby-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ep_dto = eps["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["Id"] == ep_id)
        .unwrap();
    assert_eq!(ep_dto["HasSubtitles"], true);
    check_sub_dto(ep_dto["MediaStreams"].as_array().unwrap(), "episodes list");

    for pb_path in [
        format!("/Items/{ep_id}/PlaybackInfo"),
        format!("/Users/{user_id}/Items/{ep_id}/PlaybackInfo"),
    ] {
        let (st, _, pb) = send_json(
            &app,
            Request::post(&pb_path)
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "PlaybackInfo path={pb_path}");
        assert_eq!(pb["MediaSources"][0]["DefaultSubtitleStreamIndex"], 100);
        assert!(pb["MediaSources"][0]["ETag"].as_str().is_some_and(|s| !s.is_empty()));
        check_sub_dto(
            pb["MediaSources"][0]["MediaStreams"].as_array().unwrap(),
            &pb_path,
        );
    }

    // 1) 无认证头 GET
    let resp = app
        .clone()
        .oneshot(Request::get(&expected_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/x-ssa"));
    assert_eq!(
        String::from_utf8(collect_bytes(resp.into_body()).await).unwrap(),
        ssa_content
    );

    // 2) 无认证头 HEAD
    let head_resp = app
        .clone()
        .oneshot(Request::head(&expected_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert!(head_resp.headers().contains_key(header::CONTENT_LENGTH));
    assert!(collect_bytes(head_resp.into_body()).await.is_empty());

    // 3) 有效 api_key -> 200；无效 api_key -> 401
    let ok_tok = app
        .clone()
        .oneshot(
            Request::get(format!("{expected_url}?api_key={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_tok.status(), StatusCode::OK);

    let bad_tok = app
        .clone()
        .oneshot(
            Request::get(format!("{expected_url}?api_key=invalid-token"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_tok.status(), StatusCode::UNAUTHORIZED);

    // 4) 路由变体：无 ticks、小写 stream、/emby 前缀、item_id 作为 media_source_id
    for variant in [
        format!("/Videos/{ep_id}/{file_id}/Subtitles/100/Stream.ssa"),
        format!("/Videos/{ep_id}/{file_id}/Subtitles/100/0/stream.ssa"),
        format!("/emby{expected_url}"),
        format!("/Videos/{ep_id}/{ep_id}/Subtitles/100/0/Stream.ssa"),
    ] {
        let r = app
            .clone()
            .oneshot(Request::get(&variant).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "variant={variant}");
    }

    // 5) 按需格式转换：SSA -> SRT & SSA -> VTT
    let srt_resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{ep_id}/{file_id}/Subtitles/100/0/Stream.srt"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(srt_resp.status(), StatusCode::OK);
    let srt_body = String::from_utf8(collect_bytes(srt_resp.into_body()).await).unwrap();
    assert!(srt_body.contains("00:00:01,200 --> 00:00:04,800"));
    assert!(srt_body.contains("惊人的强殖装甲\n凯普降临"));
    assert!(!srt_body.contains("\\an8"));

    let vtt_resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{ep_id}/{file_id}/Subtitles/100/0/Stream.vtt"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vtt_resp.status(), StatusCode::OK);
    let vtt_body = String::from_utf8(collect_bytes(vtt_resp.into_body()).await).unwrap();
    assert!(vtt_body.starts_with("WEBVTT\n\n"));
    assert!(vtt_body.contains("00:00:01.200 --> 00:00:04.800"));

    // 6) 跨条目隔离：用其他 item_id 访问该 file_id 的字幕 -> 404
    let cross_resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/Videos/{other_ep_id}/{file_id}/Subtitles/100/0/Stream.ssa"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_resp.status(), StatusCode::NOT_FOUND);

    // 7) 对齐官方 OpenAPI Stable 12.4.0 Schema 字段校验
    assert_eq!(detail["MediaSourceCount"], 1);
    assert_eq!(detail["EnableMediaSourceDisplay"], true);
    let ms0 = &detail["MediaSources"][0];
    assert_eq!(ms0["RequiresLooping"], false);
    assert_eq!(ms0["UseMostCompatibleTranscodingProfile"], false);
    assert_eq!(ms0["HasSegments"], false);
    assert_eq!(ms0["MediaAttachments"], json!([]));
    for s in ms0["MediaStreams"].as_array().unwrap() {
        let vr = s["VideoRange"].as_str().unwrap_or("");
        assert!(
            matches!(vr, "Unknown" | "SDR" | "HDR"),
            "VideoRange must match OpenAPI enum, got: {vr}"
        );
        assert!(s["VideoRangeType"].is_string(), "missing VideoRangeType");
        assert!(s["IsInterlaced"].is_boolean(), "missing IsInterlaced");
        assert!(
            s["IsHearingImpaired"].is_boolean(),
            "missing IsHearingImpaired"
        );
        assert!(
            s["SupportsExternalStream"].is_boolean(),
            "missing SupportsExternalStream"
        );
    }

    // 8) PlaybackInfo POST JSON PlaybackInfoDto 轨道选择与关闭字幕 (-1)
    let (st, _, pb_pick) = send_json(
        &app,
        Request::post(format!("/Items/{ep_id}/PlaybackInfo"))
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "MediaSourceId": file_id,
                    "SubtitleStreamIndex": 100
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pb_pick["MediaSources"][0]["DefaultSubtitleStreamIndex"], 100);

    let (st, _, pb_off) = send_json(
        &app,
        Request::post(format!("/Items/{ep_id}/PlaybackInfo"))
            .header("x-emby-token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "SubtitleStreamIndex": -1 }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(pb_off["MediaSources"][0]["DefaultSubtitleStreamIndex"].is_null());

    // 9) 官方 HLS subtitles.m3u8 播放列表与 addVttTimeMap=true 参数支持
    let m3u8_resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/Videos/{ep_id}/{file_id}/Subtitles/100/subtitles.m3u8"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(m3u8_resp.status(), StatusCode::OK);
    assert!(m3u8_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("application/vnd.apple.mpegurl"));
    let m3u8_body = String::from_utf8(collect_bytes(m3u8_resp.into_body()).await).unwrap();
    assert!(m3u8_body.contains("#EXTM3U"));
    assert!(m3u8_body.contains("0/Stream.vtt?addVttTimeMap=true"));

    let vtt_map_resp = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/Videos/{ep_id}/{file_id}/Subtitles/100/0/Stream.vtt?addVttTimeMap=true"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vtt_map_resp.status(), StatusCode::OK);
    let vtt_map_body = String::from_utf8(collect_bytes(vtt_map_resp.into_body()).await).unwrap();
    assert!(vtt_map_body.contains("X-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000"));
}

#[tokio::test]
async fn jellyfin_persons_studios_similar_ancestors_and_extras() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let movies_dir = tmp.path().join("media").join("Movies");
    let m1_dir = movies_dir.join("Dune (2021)");
    let m2_dir = movies_dir.join("Blade Runner 2049 (2017)");
    let trailers_dir = m1_dir.join("Trailers");
    let extras_dir = m1_dir.join("Extras");
    fs::create_dir_all(&trailers_dir).unwrap();
    fs::create_dir_all(&extras_dir).unwrap();
    fs::create_dir_all(&m2_dir).unwrap();

    fs::write(m1_dir.join("Dune.2021.mkv"), b"MAIN_MOVIE_1_CONTENT").unwrap();
    fs::write(
        m1_dir.join("movie.nfo"),
        r#"<movie>
            <title>沙丘</title><year>2021</year>
            <genre>科幻</genre><genre>冒险</genre>
            <studio>Legendary Pictures</studio>
            <actor><name>Denis Villeneuve</name><role>Director</role></actor>
            <director>Denis Villeneuve</director>
            <uniqueid type="tmdb">438631</uniqueid>
        </movie>"#,
    )
    .unwrap();
    let trailer_bytes = b"TRAILER_206_RANGE_DATA_0123456789";
    fs::write(trailers_dir.join("Official Trailer.mp4"), trailer_bytes).unwrap();
    fs::write(extras_dir.join("Making Of.mp4"), b"BEHIND_THE_SCENES_MOCK").unwrap();

    fs::write(m2_dir.join("Blade.Runner.2049.2017.mkv"), b"MAIN_MOVIE_2_CONTENT").unwrap();
    fs::write(
        m2_dir.join("movie.nfo"),
        r#"<movie>
            <title>银翼杀手2049</title><year>2017</year>
            <genre>科幻</genre>
            <studio>Legendary Pictures</studio>
            <director>Denis Villeneuve</director>
            <uniqueid type="tmdb">335984</uniqueid>
        </movie>"#,
    )
    .unwrap();

    let paths = AppPaths::from_data_dir(data_dir);
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let cfg = paths.load_or_create_config().unwrap();
    let state = AppState::new(Arc::new(cfg), Arc::new(paths.clone()), db);
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "Username": "admin", "Pw": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["AccessToken"].as_str().unwrap().to_string();
    let user_id = login["User"]["Id"].as_str().unwrap().to_string();

    let (st, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "电影",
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

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1) /Persons 与 /Items?PersonIds=... 跨片反查
    let (st, _, persons) = send_json(
        &app,
        Request::get("/Persons?SearchTerm=Denis")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(persons["TotalRecordCount"], 1);
    let pid = persons["Items"][0]["Id"].as_str().unwrap().to_string();
    assert!(pid.starts_with("person_"));

    let (st, _, by_person) = send_json(
        &app,
        Request::get(format!("/Items?PersonIds={pid}&Recursive=true"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_person["TotalRecordCount"], 2, "应跨片反查出两部电影");
    let m1_id = by_person["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["Name"] == "沙丘")
        .unwrap()["Id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2) /Studios
    let (st, _, studios) = send_json(
        &app,
        Request::get("/Studios")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(studios["Items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["Name"] == "Legendary Pictures" && s["ChildCount"] == 2));

    // 3) /Similar 与 /Ancestors
    let (st, _, similar) = send_json(
        &app,
        Request::get(format!("/Items/{m1_id}/Similar"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(similar["TotalRecordCount"], 1);
    assert_eq!(similar["Items"][0]["Name"], "银翼杀手2049");

    let (st, _, ancestors) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/{m1_id}/Ancestors"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ancestors.as_array().unwrap().len(), 1);
    assert_eq!(ancestors[0]["Id"], lib_id);

    // 4) /LocalTrailers 与 /SpecialFeatures + 206 Range 直连播放
    let (st, _, trailers) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/{m1_id}/LocalTrailers"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(trailers.as_array().unwrap().len(), 1);
    let trailer_id = trailers[0]["Id"].as_str().unwrap().to_string();

    let (st, _, specials) = send_json(
        &app,
        Request::get(format!("/Users/{user_id}/Items/{m1_id}/SpecialFeatures"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(specials.as_array().unwrap().len(), 1);

    let stream_resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{trailer_id}/stream?static=true"))
                .header("X-Emby-Token", &token)
                .header(header::RANGE, "bytes=0-6")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::PARTIAL_CONTENT);
    let chunk = collect_bytes(stream_resp.into_body()).await;
    assert_eq!(&chunk[..], b"TRAILER");
}

#[tokio::test]
async fn admin_metadata_image_proxy_fetches_valid_images_and_blocks_ssrf() {
    use axum::{routing::get, Router};

    let mut png_bytes = Vec::new();
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .unwrap();
    let png_for_route = png_bytes.clone();

    let mock_app = Router::new()
        .route(
            "/poster.png",
            get(move || {
                let b = png_for_route.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/png")],
                        b,
                    )
                }
            }),
        )
        .route(
            "/redirect.png",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/poster.png")],
                    Body::empty(),
                )
            }),
        )
        .route(
            "/not-image.html",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html")],
                    "<html>not image</html>",
                )
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let tmp = TempDir::new().unwrap();
    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(cfg, paths, db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let admin_token = login["token"].as_str().unwrap().to_string();

    // 创建普通用户
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/users")
            .header("X-Emby-Token", &admin_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "guest", "password": "guestpassword", "is_admin": false, "library_ids": [] }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, guest_login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "guest", "password": "guestpassword" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let guest_token = guest_login["token"].as_str().unwrap().to_string();

    let poster_url = format!("{mock_base}/poster.png");
    let enc = |s: &str| urlencoding::encode(s).into_owned();

    // 1) 未登录 401
    let r = app
        .clone()
        .oneshot(
            Request::get(format!("/api/admin/metadata/image-proxy?url={}", enc(&poster_url)))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // 2) 非管理员 403
    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/metadata/image-proxy?url={}&api_key={guest_token}",
                enc(&poster_url)
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // 3) SSRF 防护：未配置的本地地址、元数据地址、非 http(s) 协议一律 400
    for blocked in [
        poster_url.as_str(),
        "http://169.254.169.254/latest/meta-data",
        "file:///etc/passwd",
    ] {
        let r = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/admin/metadata/image-proxy?url={}&api_key={admin_token}",
                    enc(blocked)
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "expected blocked: {blocked}");
    }

    // 4) 配置 mock 为 plex_metadata_url 后：合法 PNG 返回 200，重定向可跟随，非图片被拒绝
    let mut settings = db.get_settings().unwrap();
    settings.plex_metadata_url = mock_base.clone();
    db.save_settings(&settings).unwrap();

    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/metadata/image-proxy?url={}&api_key={admin_token}",
                enc(&poster_url)
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        r.headers().get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(r
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("max-age=3600"));
    assert_eq!(collect_bytes(r.into_body()).await, png_bytes);

    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/metadata/image-proxy?url={}&api_key={admin_token}",
                enc(&format!("{mock_base}/redirect.png"))
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(collect_bytes(r.into_body()).await, png_bytes);

    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/metadata/image-proxy?url={}&api_key={admin_token}",
                enc(&format!("{mock_base}/not-image.html"))
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn plex_artwork_migration_full_lifecycle_e2e() {
    let tmp = TempDir::new().unwrap();
    let movie_dir = tmp.path().join("movies").join("Dune (2021)");
    fs::create_dir_all(&movie_dir).unwrap();
    fs::write(movie_dir.join("Dune.2021.mp4"), b"FAKE_MP4").unwrap();

    // 生成两张合法但不同的测试图片（1x1 与 2x2 PNG）
    let mut png1 = Vec::new();
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut std::io::Cursor::new(&mut png1), image::ImageFormat::Png)
        .unwrap();
    let mut png2 = Vec::new();
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut std::io::Cursor::new(&mut png2), image::ImageFormat::Png)
        .unwrap();

    // 写入本地侧载 poster.png 与 fanart.png
    fs::write(movie_dir.join("poster.png"), &png2).unwrap();
    fs::write(movie_dir.join("fanart.png"), &png2).unwrap();

    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let state = AppState::new(cfg, paths, db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "电影",
                    "collection_type": "movies",
                    "paths": [tmp.path().join("movies").to_string_lossy()],
                    "agent": "tv.plex.agents.localmedia",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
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

    let (st, _, list) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={lib_id}&types=Movie"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let item_id = list["items"][0]["id"].as_str().unwrap().to_string();

    // 1) 首次上传 png1：持久化保存、仅锁字段级 poster，不置 metadata_locked = true
    let (st, _, up1) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{item_id}/artwork/upload?image_type=primary"))
            .header("X-Emby-Token", &token)
            .body(Body::from(png1.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(up1["deduplicated"], false);
    let up_key = up1["key"].as_str().unwrap().to_string();
    assert!(up_key.starts_with("upload://primary/"));
    assert_eq!(up1["locked_fields"], json!(["poster"]));
    let item_after_up = db.get_media_item(&item_id).unwrap().unwrap();
    assert!(!item_after_up.metadata_locked);

    // 2) 重复上传相同字节 png1：SHA-256 去重命中
    let (st, _, up2) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{item_id}/artwork/upload?image_type=primary"))
            .header("X-Emby-Token", &token)
            .body(Body::from(png1.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(up2["deduplicated"], true);
    assert_eq!(up2["key"], json!(up_key));

    // 3) 候选列表应同时包含 upload（选中）和 local，且无重复 current 卡片
    let (st, _, cands) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{item_id}/artwork/candidates"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let posters = cands["posters"].as_array().unwrap();
    assert!(posters.iter().any(|p| p["source"] == "upload" && p["selected"] == true));
    assert!(posters.iter().any(|p| p["source"] == "local"));
    assert!(!posters.iter().any(|p| p["source"] == "current"));
    let local_key = posters
        .iter()
        .find(|p| p["source"] == "local")
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();

    // 4) 读取候选文件：upload 与 local 均返回 200，路径穿越被拒 400
    let enc = |s: &str| urlencoding::encode(s).into_owned();
    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/media/{item_id}/artwork/file?key={}&api_key={token}",
                enc(&up_key)
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(collect_bytes(r.into_body()).await, png1);

    let r = app
        .clone()
        .oneshot(
            Request::get(format!(
                "/api/admin/media/{item_id}/artwork/file?key={}&api_key={token}",
                enc("upload://primary/../../secret.txt")
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // 5) 切换选中为本地侧载海报
    let (st, _, sel) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{item_id}/artwork/select"))
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "image_type": "primary", "key": local_key }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sel["image_paths"]["primary"]
        .as_str()
        .unwrap()
        .ends_with("poster.png"));

    // 6) Plex 原生接口：GET /posters、GET /arts、PUT /poster、DELETE /poster
    let (st, _, plex_posters) = send_json(
        &app,
        Request::get(format!("/library/metadata/{item_id}/posters"))
            .header("X-Plex-Token", &token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(plex_posters["MediaContainer"]["Photo"].as_array().unwrap().len() >= 2);

    let (st, _, plex_arts) = send_json(
        &app,
        Request::get(format!("/library/metadata/{item_id}/arts"))
            .header("X-Plex-Token", &token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!plex_arts["MediaContainer"]["Photo"].as_array().unwrap().is_empty());

    let r = app
        .clone()
        .oneshot(
            Request::put(format!(
                "/library/metadata/{item_id}/poster?url={}",
                enc(&up_key)
            ))
            .header("X-Plex-Token", &token)
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // 7) 删除已上传图：因为它是当前选中图，应自动清空 active
    let (st, _, del_up) = send_json(
        &app,
        Request::delete(format!(
            "/api/admin/media/{item_id}/artwork/upload?image_type=primary&key={}",
            enc(&up_key)
        ))
        .header("X-Emby-Token", &token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_up["cleared_active"], true);

    // 8) 清除并解锁
    let (st, _, clr) = send_json(
        &app,
        Request::delete(format!("/api/admin/media/{item_id}/artwork?image_type=primary&unlock=1"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(clr["locked_fields"], json!([]));
}

#[tokio::test]
async fn season_rules_naming_distinct_posters_and_manual_artwork_e2e() {
    let make_png = |w: u32, h: u32| -> Vec<u8> {
        let mut buf = Vec::new();
        image::DynamicImage::new_rgb8(w, h)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    };
    let png_shared = make_png(2, 2);
    let png_s1 = make_png(3, 4);
    let png_s2 = make_png(5, 6);
    let png_s3 = make_png(7, 8);
    let png_manual = make_png(9, 10);

    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_base = format!("http://{mock_addr}");

    let mb_for_router = mock_base.clone();
    let shared_b = png_shared.clone();
    let s1_b = png_s1.clone();
    let s2_b = png_s2.clone();
    let s3_b = png_s3.clone();

    let mock_app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "MediaContainer": {
                        "title": "Mock Plex",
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
            axum::routing::post({
                let mb = mb_for_router.clone();
                move || {
                    let mb = mb.clone();
                    async move {
                        axum::Json(json!({
                            "MediaContainer": {
                                "Metadata": [{
                                    "ratingKey": "show1",
                                    "guid": "plex://show/show1",
                                    "type": "show",
                                    "title": "魔道祖师",
                                    "year": 2018,
                                    "thumb": format!("{mb}/img/shared.png")
                                }]
                            }
                        }))
                    }
                }
            }),
        )
        .route(
            "/library/metadata/{key}",
            axum::routing::get({
                let mb = mb_for_router.clone();
                move |axum::extract::Path(key): axum::extract::Path<String>| {
                    let mb = mb.clone();
                    async move {
                        if key == "show1" {
                            axum::Json(json!({
                                "MediaContainer": {
                                    "Metadata": [{
                                        "ratingKey": "show1",
                                        "guid": "plex://show/show1",
                                        "type": "show",
                                        "title": "魔道祖师",
                                        "year": 2018,
                                        "summary": "动漫简介",
                                        "thumb": format!("{mb}/img/shared.png"),
                                        "art": format!("{mb}/img/shared.png")
                                    }]
                                }
                            }))
                        } else {
                            axum::Json(json!({ "MediaContainer": { "Metadata": [] } }))
                        }
                    }
                }
            }),
        )
        .route(
            "/library/metadata/{key}/children",
            axum::routing::get({
                let mb = mb_for_router.clone();
                move |axum::extract::Path(key): axum::extract::Path<String>| {
                    let mb = mb.clone();
                    async move {
                        if key == "show1" {
                            // 故意让 3 个季的 thumb 完全相同且有不同中文副标题，模拟截图故障场景
                            axum::Json(json!({
                                "MediaContainer": {
                                    "Metadata": [
                                        {
                                            "ratingKey": "season1",
                                            "index": 1,
                                            "title": "前尘篇",
                                            "thumb": format!("{mb}/img/shared.png"),
                                            "parentThumb": format!("{mb}/img/shared.png")
                                        },
                                        {
                                            "ratingKey": "season2",
                                            "index": 2,
                                            "title": "羡云篇",
                                            "thumb": format!("{mb}/img/shared.png"),
                                            "parentThumb": format!("{mb}/img/shared.png")
                                        },
                                        {
                                            "ratingKey": "season3",
                                            "index": 3,
                                            "title": "完结篇",
                                            "thumb": format!("{mb}/img/shared.png"),
                                            "parentThumb": format!("{mb}/img/shared.png")
                                        }
                                    ]
                                }
                            }))
                        } else {
                            axum::Json(json!({
                                "MediaContainer": {
                                    "Metadata": [{
                                        "ratingKey": format!("{key}_ep1"),
                                        "index": 1,
                                        "title": format!("{key} 第一集")
                                    }]
                                }
                            }))
                        }
                    }
                }
            }),
        )
        .route(
            "/library/metadata/{key}/images",
            axum::routing::get({
                let mb = mb_for_router.clone();
                move |axum::extract::Path(key): axum::extract::Path<String>| {
                    let mb = mb.clone();
                    async move {
                        let imgs = match key.as_str() {
                            "season1" => json!([
                                { "type": "coverPoster", "url": format!("{mb}/img/s1.png"), "language": "zh" },
                                { "type": "coverPoster", "url": format!("{mb}/img/shared.png") }
                            ]),
                            "season2" => json!([
                                { "type": "coverPoster", "url": format!("{mb}/img/s2.png"), "language": "zh" },
                                { "type": "coverPoster", "url": format!("{mb}/img/shared.png") }
                            ]),
                            "season3" => json!([
                                { "type": "coverPoster", "url": format!("{mb}/img/s3.png"), "language": "zh" },
                                { "type": "coverPoster", "url": format!("{mb}/img/shared.png") }
                            ]),
                            "show1" => json!([
                                { "type": "coverPoster", "url": format!("{mb}/img/shared.png"), "language": "zh" }
                            ]),
                            _ => json!([]),
                        };
                        axum::Json(json!({ "MediaContainer": { "Image": imgs } }))
                    }
                }
            }),
        )
        .route(
            "/img/{name}",
            axum::routing::get(move |axum::extract::Path(name): axum::extract::Path<String>| {
                let data = match name.as_str() {
                    "s1.png" => s1_b.clone(),
                    "s2.png" => s2_b.clone(),
                    "s3.png" => s3_b.clone(),
                    _ => shared_b.clone(),
                };
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/png")],
                        data,
                    )
                }
            }),
        );

    let server_handle = tokio::spawn(async move {
        axum::serve(mock_listener, mock_app).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let show_dir = tmp.path().join("anime").join("魔道祖师 (2018)");
    for sn in 1..=3 {
        let sdir = show_dir.join(format!("Season 0{sn}"));
        fs::create_dir_all(&sdir).unwrap();
        fs::write(sdir.join(format!("MDZS.S0{sn}E01.mp4")), b"FAKE_MP4").unwrap();
    }
    // 故意写一个带副标题的 season01.nfo，验证默认关闭 use_season_titles 时仍命名为“第一季”
    fs::write(
        show_dir.join("Season 01").join("season.nfo"),
        "<season><title>前尘篇 NFO</title></season>",
    )
    .unwrap();

    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let mut settings = db.get_settings().unwrap();
    settings.plex_metadata_enabled = true;
    settings.plex_metadata_url = mock_base.clone();
    db.save_settings(&settings).unwrap();

    let state = AppState::new(cfg, paths, db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "collection_type": "tvshows",
                    "paths": [tmp.path().join("anime").to_string_lossy()],
                    "agent": "tv.plex.agents.series",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_id = lib["id"].as_str().unwrap().to_string();

    let (st, _, scan_res) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{lib_id}/scan"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(scan_res["status"], json!("completed"));

    // 1) 校验 3 个季按顺序命名为 第一季 / 第二季 / 第三季，保留副标题到 original_title
    let (st, _, series_list) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={lib_id}&types=Series"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let series_id = series_list["items"][0]["id"].as_str().unwrap().to_string();

    let (st, _, detail) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{series_id}"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let seasons = detail["seasons"].as_array().unwrap();
    assert_eq!(seasons.len(), 3);
    let titles: Vec<&str> = seasons
        .iter()
        .map(|s| s["season"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["第一季", "第二季", "第三季"]);
    assert_eq!(
        seasons[0]["season"]["original_title"].as_str(),
        Some("前尘篇 NFO")
    );
    assert_eq!(
        seasons[1]["season"]["original_title"].as_str(),
        Some("羡云篇")
    );
    assert_eq!(
        seasons[2]["season"]["original_title"].as_str(),
        Some("完结篇")
    );

    // 2) 校验 3 个季的封面图各不相同且分别对应各自的季专属海报
    let s1_id = seasons[0]["season"]["id"].as_str().unwrap().to_string();
    let s2_id = seasons[1]["season"]["id"].as_str().unwrap().to_string();
    let s3_id = seasons[2]["season"]["id"].as_str().unwrap().to_string();

    let fetch_primary = |id: &str| {
        let app = app.clone();
        let token = token.clone();
        let url = format!("/Items/{id}/Images/Primary?api_key={token}");
        async move {
            let r = app.oneshot(Request::get(url).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
            collect_bytes(r.into_body()).await
        }
    };
    let img1 = fetch_primary(&s1_id).await;
    let img2 = fetch_primary(&s2_id).await;
    let img3 = fetch_primary(&s3_id).await;
    assert_eq!(img1, png_s1);
    assert_eq!(img2, png_s2);
    assert_eq!(img3, png_s3);
    assert_ne!(img1, img2);
    assert_ne!(img2, img3);
    assert_ne!(img1, img3);

    // 3) 季候选海报 API 返回季专属及剧集候选
    let (st, _, cands) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{s1_id}/artwork/candidates"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let posters = cands["posters"].as_array().unwrap();
    assert!(posters.iter().any(|p| p["url"].as_str().unwrap_or("").contains("/img/s1.png")));
    assert!(posters.iter().any(|p| p["url"].as_str().unwrap_or("").contains("/img/shared.png")));

    // 4) 手工上传第一季自定义封面，验证仅锁字段级 poster，不误置 metadata_locked = true
    let (st, _, up) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{s1_id}/artwork/upload?image_type=primary"))
            .header("X-Emby-Token", &token)
            .body(Body::from(png_manual.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(up["locked_fields"], json!(["poster"]));
    let s1_after_up = db.get_media_item(&s1_id).unwrap().unwrap();
    assert!(!s1_after_up.metadata_locked);
    assert_eq!(fetch_primary(&s1_id).await, png_manual);

    // 5) 执行剧集刷新，验证第一季手工封面未被覆盖、标题仍为“第一季”
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{series_id}/refresh"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let s1_after_ref = db.get_media_item(&s1_id).unwrap().unwrap();
    assert_eq!(s1_after_ref.title, "第一季");
    assert_eq!(fetch_primary(&s1_id).await, png_manual);
    assert_eq!(fetch_primary(&s2_id).await, png_s2);
    assert_eq!(fetch_primary(&s3_id).await, png_s3);

    // 6) 通过候选列表手工切换第一季封面为 s2.png 候选项
    let (st, _, sel) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{s1_id}/artwork/select"))
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "image_type": "primary",
                    "key": format!("{mock_base}/img/s1.png")
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sel["locked_fields"], json!(["poster"]));
    assert_eq!(fetch_primary(&s1_id).await, png_s1);

    server_handle.abort();
}

#[tokio::test]
async fn plex_full_artwork_candidates_thumb_art_en_fallback_and_refresh_e2e() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let tmp = TempDir::new().unwrap();
    let tv_dir = tmp.path().join("tv").join("Evangelion (1995)");
    std::fs::create_dir_all(&tv_dir).unwrap();
    std::fs::write(tv_dir.join("Evangelion S01E01.mp4"), b"dummy").unwrap();

    let refreshed = Arc::new(AtomicBool::new(false));
    let refreshed_mock = refreshed.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock_base = format!("http://127.0.0.1:{port}");
    let mb = mock_base.clone();

    let mock_app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "MediaProvider": {
                        "identifier": "tv.plex.provider.metadata",
                        "Feature": [
                            { "type": "metadata", "key": "/library/metadata" },
                            { "type": "match", "key": "/library/metadata/matches" }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/library/metadata/eva",
            axum::routing::get({
                let mb = mb.clone();
                let refreshed_mock = refreshed_mock.clone();
                move |axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let mb = mb.clone();
                    let is_ref = refreshed_mock.load(Ordering::SeqCst);
                    async move {
                        let lang = q.get("X-Plex-Language").map(String::as_str).unwrap_or("");
                        if lang.starts_with("en") {
                            return axum::Json(json!({
                                "MediaContainer": {
                                    "Metadata": [{
                                        "ratingKey": "eva",
                                        "type": "show",
                                        "title": "Neon Genesis Evangelion",
                                        "Thumb": [
                                            {
                                                "key": format!("{mb}/img/eva-en-1.jpg"),
                                                "previewKey": format!("{mb}/img/eva-en-1-sm.jpg"),
                                                "source": "tmdb",
                                                "width": 1000,
                                                "height": 1500
                                            },
                                            {
                                                "key": format!("{mb}/img/eva-en-2.jpg"),
                                                "source": "tvdb",
                                                "width": 680,
                                                "height": 1000
                                            }
                                        ],
                                        "Art": [
                                            {
                                                "key": format!("{mb}/img/bg-en-1.jpg"),
                                                "source": "fanart",
                                                "width": 1920,
                                                "height": 1080
                                            }
                                        ]
                                    }]
                                }
                            }));
                        }

                        let mut thumbs = vec![
                            json!({
                                "key": format!("{mb}/img/eva-zh.jpg"),
                                "previewKey": format!("{mb}/img/eva-zh-sm.jpg"),
                                "source": "tmdb",
                                "width": 2000,
                                "height": 3000
                            }),
                            json!({
                                "key": format!("{mb}/img/eva-tvdb.jpg"),
                                "source": "tvdb",
                                "width": 680,
                                "height": 1000
                            }),
                        ];
                        if is_ref {
                            thumbs.push(json!({
                                "key": format!("{mb}/img/eva-new.jpg"),
                                "source": "fanart",
                                "width": 1000,
                                "height": 1426
                            }));
                        }
                        axum::Json(json!({
                            "MediaContainer": {
                                "Metadata": [{
                                    "ratingKey": "eva",
                                    "type": "show",
                                    "title": "新世纪福音战士",
                                    "Image": [
                                        {
                                            "type": "coverPoster",
                                            "url": format!("{mb}/img/eva-zh.jpg"),
                                            "language": "zh"
                                        }
                                    ],
                                    "OriginalImage": [
                                        {
                                            "type": "coverPoster",
                                            "url": format!("{mb}/img/eva-ja.jpg"),
                                            "language": "ja"
                                        }
                                    ],
                                    "Thumb": thumbs,
                                    "Art": [
                                        {
                                            "key": format!("{mb}/img/bg-zh.jpg"),
                                            "previewKey": format!("{mb}/img/bg-zh-sm.jpg"),
                                            "source": "tmdb",
                                            "width": 3840,
                                            "height": 2160
                                        }
                                    ]
                                }]
                            }
                        }))
                    }
                }
            }),
        )
        .route(
            "/library/metadata/eva/images",
            axum::routing::get({
                let mb = mb.clone();
                move |axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let mb = mb.clone();
                    async move {
                        let lang = q.get("X-Plex-Language").map(String::as_str).unwrap_or("");
                        let imgs = if lang.starts_with("en") {
                            vec![json!({
                                "type": "coverPoster",
                                "url": format!("{mb}/img/eva-en-img.jpg"),
                                "language": "en"
                            })]
                        } else {
                            vec![json!({
                                "type": "coverPoster",
                                "url": format!("{mb}/img/eva-zh.jpg"),
                                "language": "zh"
                            })]
                        };
                        axum::Json(json!({
                            "MediaContainer": {
                                "Image": imgs
                            }
                        }))
                    }
                }
            }),
        );

    let server_handle = tokio::spawn(async move {
        axum::serve(listener, mock_app).await.unwrap();
    });

    let paths = Arc::new(AppPaths::from_data_dir(tmp.path().join("data")));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);
    let mut settings = db.get_settings().unwrap();
    settings.plex_metadata_enabled = true;
    settings.plex_metadata_url = mock_base.clone();
    settings.plex_metadata_token = "test-plex-tok".to_string();
    settings.language = "zh-CN".to_string();
    db.save_settings(&settings).unwrap();

    let state = AppState::new(cfg, paths, db.clone());
    let app = build_app(state);

    let (st, _, login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = login["token"].as_str().unwrap().to_string();

    let (st, _, lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "动漫",
                    "collection_type": "tvshows",
                    "paths": [tmp.path().join("tv").to_string_lossy()],
                    "language": "zh-CN",
                    "agent": "tv.plex.agents.series",
                    "auto_scan": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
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

    let series_id = db
        .list_items_in_library(&lib_id)
        .unwrap()
        .into_iter()
        .find(|m| m.item_type == "Series")
        .unwrap()
        .id;
    let mut srec = db.get_media_item(&series_id).unwrap().unwrap();
    srec.plex_guid = Some("plex://show/eva".to_string());
    db.upsert_media_item(&srec).unwrap();

    // 1) 首次拉取：应合并 zh 详情 Thumb[]/Art[]/OriginalImage[] + zh /images + en-US 补拉池
    let (st, _, cands) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{series_id}/artwork/candidates"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let posters = cands["posters"].as_array().unwrap();
    let backdrops = cands["backdrops"].as_array().unwrap();

    let zh_cand = posters
        .iter()
        .find(|p| p["apply_url"] == format!("{mock_base}/img/eva-zh.jpg"))
        .expect("should contain zh poster");
    assert_eq!(zh_cand["url"], format!("{mock_base}/img/eva-zh-sm.jpg"));
    assert_eq!(zh_cand["dimensions"], "2000×3000");
    assert_eq!(zh_cand["label"], "zh · TMDB");

    assert!(posters
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-tvdb.jpg")
            && p["label"] == "TVDB"));
    assert!(posters
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-ja.jpg")));
    assert!(posters
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-en-1.jpg")));
    assert!(posters
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-en-2.jpg")));
    assert!(posters
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-en-img.jpg")));
    assert!(backdrops
        .iter()
        .any(|b| b["apply_url"] == format!("{mock_base}/img/bg-zh.jpg")
            && b["dimensions"] == "3840×2160"));
    assert!(backdrops
        .iter()
        .any(|b| b["apply_url"] == format!("{mock_base}/img/bg-en-1.jpg")
            && b["label"] == "Fanart"));

    // URL 去重检查
    let keys: std::collections::HashSet<&str> = posters
        .iter()
        .filter_map(|p| p["key"].as_str())
        .collect();
    assert_eq!(keys.len(), posters.len());

    // 2) Plex 原生 /posters 与 /arts 也返回完整候选图
    let (st, _, plex_posters) = send_json(
        &app,
        Request::get(format!("/library/metadata/{series_id}/posters"))
            .header("X-Plex-Token", &token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        plex_posters["MediaContainer"]["Photo"]
            .as_array()
            .unwrap()
            .len()
            >= 6
    );
    let (st, _, plex_arts) = send_json(
        &app,
        Request::get(format!("/library/metadata/{series_id}/arts"))
            .header("X-Plex-Token", &token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        plex_arts["MediaContainer"]["Photo"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );

    // 3) 上游新增候选图后，?refresh=1 必须绕过缓存并拉回新图
    refreshed.store(true, Ordering::SeqCst);
    let (st, _, cands_cached) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{series_id}/artwork/candidates"))
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!cands_cached["posters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-new.jpg")));

    let (st, _, cands_fresh) = send_json(
        &app,
        Request::get(format!(
            "/api/admin/media/{series_id}/artwork/candidates?refresh=1"
        ))
        .header("X-Emby-Token", &token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cands_fresh["posters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["apply_url"] == format!("{mock_base}/img/eva-new.jpg")
            && p["label"] == "Fanart"));

    server_handle.abort();
}

#[tokio::test]
async fn first_boot_pairing_code_setup_retry_refresh_and_no_default_password() {
    use qnap_media_hub::auth::pairing::parse_pairing_code_file;

    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let paths = Arc::new(AppPaths::from_data_dir(&data_dir));
    let cfg = Arc::new(paths.load_or_create_config().unwrap());
    let db = Database::open(&paths.db_path).unwrap();

    // 1. 全新数据库不得预置任何默认管理员
    assert!(!db.has_admin_user().unwrap());
    assert!(db.get_user_by_username("admin").unwrap().is_none());

    let state1 = AppState::new(cfg.clone(), paths.clone(), db.clone());
    let app1 = build_app(state1);

    // 2. 启动后应生成 0600 权限的 pairing-code.txt，且公开状态标记为未完成初始化
    assert!(paths.pairing_code_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&paths.pairing_code_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let code1 =
        parse_pairing_code_file(&fs::read_to_string(&paths.pairing_code_path).unwrap()).unwrap();

    let (st, _, boot_st) = send_json(
        &app1,
        Request::get("/api/admin/bootstrap/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(boot_st["needs_setup"], true);

    let (st, _, pub_info) = send_json(
        &app1,
        Request::get("/System/Info/Public")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub_info["StartupWizardCompleted"], false);

    // 3. 旧默认密码 admin / admin123 在 Web / Infuse / Plex 三端登录必须全部拒绝
    let (st, _, web_login_err) = send_json(
        &app1,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "admin" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(web_login_err["needs_setup"], true);

    let (st, _, _) = send_json(
        &app1,
        Request::post("/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "Username": "admin", "Pw": "admin" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, _) = send_json(
        &app1,
        Request::post("/api/plex/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": "admin" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. 错误配对码连续失败 5 次触发 429 限流
    for _ in 0..5 {
        let (st, _, _) = send_json(
            &app1,
            Request::post("/api/admin/bootstrap/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "pairing_code": "WRNG-CODE",
                        "username": "admin",
                        "password": "MyStrongPassword1!"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st, _, _) = send_json(
        &app1,
        Request::post("/api/admin/bootstrap/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pairing_code": code1,
                    "username": "admin",
                    "password": "MyStrongPassword1!"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // 5. 未完成配对时重启服务（重建 AppState），应自动刷新生成新配对码并重置尝试窗口
    let state2 = AppState::new(cfg.clone(), paths.clone(), db.clone());
    let app2 = build_app(state2);
    let code2 =
        parse_pairing_code_file(&fs::read_to_string(&paths.pairing_code_path).unwrap()).unwrap();
    assert_ne!(code1, code2);

    // 旧配对码应失效
    let (st, _, _) = send_json(
        &app2,
        Request::post("/api/admin/bootstrap/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pairing_code": code1,
                    "username": "admin",
                    "password": "MyStrongPassword1!"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 密码过短校验失败（400）不应销毁当前有效配对码，允许用户修正密码后立即重试
    let (st, _, _) = send_json(
        &app2,
        Request::post("/api/admin/bootstrap/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pairing_code": code2,
                    "username": "nas_owner",
                    "password": "123"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(paths.pairing_code_path.exists());

    // 6. 使用小写无连字符的新配对码重试设置密码成功
    let compact_lower = code2.replace('-', "").to_ascii_lowercase();
    let (st, _, setup_ok) = send_json(
        &app2,
        Request::post("/api/admin/bootstrap/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pairing_code": compact_lower,
                    "username": "nas_owner",
                    "password": "MyStrongPassword1!"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(setup_ok["user"]["username"], "nas_owner");
    assert_eq!(setup_ok["user"]["is_admin"], true);
    let web_tok = setup_ok["token"].as_str().unwrap().to_string();
    assert!(!web_tok.is_empty());

    // 7. 配对完成后 pairing-code.txt 必须立即销毁，重复配对返回 409，且 Infuse 可用新密码登录
    assert!(!paths.pairing_code_path.exists());

    let (st, _, boot_after) = send_json(
        &app2,
        Request::get("/api/admin/bootstrap/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(boot_after["needs_setup"], false);

    let (st, _, pub_after) = send_json(
        &app2,
        Request::get("/System/Info/Public")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pub_after["StartupWizardCompleted"], true);

    let (st, _, _) = send_json(
        &app2,
        Request::post("/api/admin/bootstrap/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pairing_code": code2,
                    "username": "hacker",
                    "password": "AnotherPassword123"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _, infuse_ok) = send_json(
        &app2,
        Request::post("/Users/AuthenticateByName")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "Username": "nas_owner", "Pw": "MyStrongPassword1!" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(infuse_ok["AccessToken"]
        .as_str()
        .is_some_and(|t| !t.is_empty()));
}

#[tokio::test]
async fn periodic_rematch_preserves_unlocked_state_and_locked_fields() {
    use axum::routing::get;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let media_dir = tmp.path().join("movies");
    fs::create_dir_all(&media_dir).unwrap();
    fs::write(media_dir.join("Inception.2010.mkv"), b"FAKE_VIDEO_DATA").unwrap();

    // 启动本地 Mock TMDB 服务
    let mock_router = axum::Router::new().route(
        "/movie/27205",
        get(|| async {
            axum::Json(json!({
                "id": 27205,
                "title": "盗梦空间（在线新标题）",
                "original_title": "Inception",
                "overview": "来自在线刷新的最新简介",
                "release_date": "2010-07-16",
                "vote_average": 8.4,
                "runtime": 148,
                "tagline": "Your mind is the scene of the crime.",
                "genres": [{ "id": 28, "name": "动作" }],
                "production_companies": [{ "id": 1, "name": "Warner Bros." }],
                "credits": { "cast": [], "crew": [] },
                "external_ids": { "imdb_id": "tt1375666" }
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    let paths_raw = AppPaths::from_data_dir(&data_dir);
    paths_raw.ensure_dirs().unwrap();
    let paths = Arc::new(paths_raw);
    let db = Database::open(&paths.db_path).unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.tmdb_api_key = "mock-key".to_string();
    settings.tmdb_api_base = format!("http://{addr}");
    settings.tmdb_image_base = format!("http://{addr}/img");
    settings.plex_metadata_enabled = false;
    db.save_settings(&settings).unwrap();

    let lib = db
        .create_library("电影", "movies", &[media_dir.to_string_lossy().to_string()], false)
        .unwrap();
    let now = qnap_media_hub::db::now_iso();
    let item_id = "m_inception_lock_test";
    db.upsert_media_item(&qnap_media_hub::db::MediaItemRecord {
        id: item_id.to_string(),
        library_id: lib.id.clone(),
        parent_id: None,
        series_id: None,
        item_type: "Movie".to_string(),
        title: "用户手工锁定标题".to_string(),
        original_title: None,
        sort_title: "用户手工锁定标题".to_string(),
        year: Some(2010),
        overview: Some("旧简介".to_string()),
        premiere_date: None,
        runtime_ticks: Some(88_812_340_000), // ffprobe 精准时长
        rating: None,
        season_number: None,
        episode_number: None,
        tmdb_id: Some("27205".to_string()),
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
        locked_fields: vec!["title".to_string()],
        labels: vec![],
        item_prefs: json!({}),
        date_added: now.clone(),
        updated_at: now,
    })
    .unwrap();

    // 1. 模拟整库/Butler 定期刷新（lock_metadata = false）：
    //    必须保留 metadata_locked = false、尊重 locked_fields=["title"]、保留 ffprobe 精准时长，并更新未锁定的 overview
    let updated = qnap_media_hub::core::scanner::rematch_item_by_tmdb(
        &db,
        &paths,
        item_id,
        "27205",
        false,
    )
    .await
    .unwrap();
    assert!(!updated.metadata_locked, "定期刷新不得误锁 metadata_locked");
    assert_eq!(updated.title, "用户手工锁定标题", "已锁定的 title 字段不得被覆写");
    assert_eq!(
        updated.overview.as_deref(),
        Some("来自在线刷新的最新简介"),
        "未锁定字段应正常刷新"
    );
    assert_eq!(
        updated.runtime_ticks,
        Some(88_812_340_000),
        "定期刷新不得覆写已有的 ffprobe 精准时长"
    );

    // 2. 模拟用户手工修正匹配（lock_metadata = true）：强制覆写并锁定
    let forced = qnap_media_hub::core::scanner::rematch_item_by_tmdb(
        &db,
        &paths,
        item_id,
        "27205",
        true,
    )
    .await
    .unwrap();
    assert!(forced.metadata_locked, "手动修正匹配应置 metadata_locked = true");
    assert_eq!(forced.title, "盗梦空间（在线新标题）");
}

#[tokio::test]
async fn batch2_gbk_subtitle_rgba_thumb_pause_webhook_and_ipv6_cors() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let media_dir = tmp.path().join("movies");
    fs::create_dir_all(&media_dir).unwrap();
    let video_path = media_dir.join("Demo.2025.mkv");
    fs::write(&video_path, b"0123456789ABCDEF").unwrap();

    // 1) 创建真实 GBK 编码中文字幕
    let srt_utf8 = "1\r\n00:00:01,000 --> 00:00:03,000\r\n你好世界，这是中文字幕\r\n";
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode(srt_utf8);
    let sub_path = media_dir.join("Demo.2025.zh.srt");
    fs::write(&sub_path, gbk_bytes.as_ref()).unwrap();

    // 2) 创建真实 RGBA 透明 PNG 封面（测试透明缩略图不再 JPEG 编码失败）
    let png_path = media_dir.join("poster.png");
    let mut rgba_img = image::RgbaImage::new(32, 32);
    for px in rgba_img.pixels_mut() {
        *px = image::Rgba([255, 128, 0, 128]);
    }
    rgba_img.save(&png_path).unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    paths.ensure_dirs().unwrap();
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    let admin = db.create_user("admin", "admin123", true).unwrap();
    let lib = db
        .create_library("电影", "movies", &[media_dir.to_string_lossy().to_string()], false)
        .unwrap();
    let now = qnap_media_hub::db::now_iso();
    let item_id = "m_batch2_demo";
    let file_id = "f_batch2_demo";
    db.upsert_media_item(&qnap_media_hub::db::MediaItemRecord {
        id: item_id.to_string(),
        library_id: lib.id.clone(),
        parent_id: None,
        series_id: None,
        item_type: "Movie".to_string(),
        title: "演示影片".to_string(),
        original_title: None,
        sort_title: "演示影片".to_string(),
        year: Some(2025),
        overview: None,
        premiere_date: None,
        runtime_ticks: Some(60_000_000_000),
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
        image_paths: qnap_media_hub::db::ImagePaths {
            primary: Some(png_path.to_string_lossy().to_string()),
            backdrop: None,
            logo: None,
            thumb: None,
        },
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
    db.upsert_media_file(&qnap_media_hub::db::MediaFileRecord {
        id: file_id.to_string(),
        item_id: item_id.to_string(),
        path: video_path.to_string_lossy().to_string(),
        size: 16,
        mtime_ms: 1000,
        container: "mkv".to_string(),
        version_label: None,
        fingerprint: "16:1000".to_string(),
        probe_status: "light".to_string(),
        duration_ms: Some(6_000_000),
        bitrate: None,
        video_codec: Some("h264".to_string()),
        audio_codec: Some("aac".to_string()),
        width: Some(1920),
        height: Some(1080),
        chapters_json: "[]".to_string(),
        probed_at: None,
        last_seen_at: now,
    })
    .unwrap();
    db.insert_external_subtitle(
        file_id,
        &qnap_media_hub::db::ExternalSubtitleRecord {
            sub_index: 100,
            path: sub_path.to_string_lossy().to_string(),
            format: "srt".to_string(),
            language: Some("zh-CN".to_string()),
            title: Some("简体中文".to_string()),
            is_forced: false,
            is_default: true,
            size: gbk_bytes.len() as i64,
            mtime_ms: 1000,
        },
    )
    .unwrap();

    let state = AppState::new(Arc::new(cfg), Arc::new(paths), db.clone());
    let mut ev_rx = state.events.subscribe();
    let token = db.create_token(&admin.id, Some("dev1"), Some("Infuse"), Some("Infuse")).unwrap();
    let app = build_app(state.clone());

    // A. GBK 字幕转 WebVTT 与原格式 .srt 直通均须输出合法 UTF-8 中文（无替换符 \u{FFFD}）
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{item_id}/{file_id}/Subtitles/100/Stream.vtt"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let vtt_body = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(vtt_body.contains("你好世界，这是中文字幕"), "VTT 乱码: {vtt_body}");
    assert!(!vtt_body.contains('\u{FFFD}'));

    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Videos/{item_id}/{file_id}/Subtitles/100/Stream.srt"))
                .header("x-emby-token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let srt_body = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(srt_body.contains("你好世界，这是中文字幕"), "SRT 乱码: {srt_body}");
    assert!(!srt_body.contains('\u{FFFD}'));

    // B. 透明 PNG 缩略图须以 image/png 返回并成功落盘缓存
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/Items/{item_id}/Images/Primary?maxWidth=16&maxHeight=16"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );

    // C. Jellyfin IsPaused 与 Webhook 状态跃迁去重
    for pos in [10_000_000i64, 20_000_000, 30_000_000] {
        let resp = app
            .clone()
            .oneshot(
                Request::post("/Sessions/Playing/Progress")
                    .header("x-emby-token", &token)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "ItemId": item_id, "PositionTicks": pos, "IsPaused": false })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }
    let resp = app
        .clone()
        .oneshot(
            Request::post("/Sessions/Playing/Progress")
                .header("x-emby-token", &token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ItemId": item_id, "PositionTicks": 40_000_000, "IsPaused": true })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(state.sessions.list_active()[0].state, "paused");

    let resp = app
        .clone()
        .oneshot(
            Request::post("/Sessions/Playing/Progress")
                .header("x-emby-token", &token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ItemId": item_id, "PositionTicks": 50_000_000, "IsPaused": false })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let mut transitions: Vec<Option<String>> = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        if let qnap_media_hub::core::events::ServerEvent::PlaybackState { transition, .. } = ev {
            transitions.push(transition);
        }
    }
    assert_eq!(
        transitions,
        vec![
            Some("playing".to_string()),
            None,
            None,
            Some("paused".to_string()),
            Some("resumed".to_string()),
        ]
    );

    // D. IPv6 本地 Origin CORS 放行
    let resp = app
        .clone()
        .oneshot(
            Request::get("/healthz")
                .header(header::ORIGIN, "http://[::1]:8620")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("http://[::1]:8620")
    );
}
