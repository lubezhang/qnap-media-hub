use std::fs;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use futures_util::StreamExt;
use http::{header, Request, StatusCode};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use qnap_infuse::api::AppState;
use qnap_infuse::build_app;
use qnap_infuse::config::{AppConfig, AppPaths};
use qnap_infuse::core::probe::{MediaTools, ProbeManager};
use qnap_infuse::db::schema::INIT_SQL;
use qnap_infuse::db::Database;

async fn collect_bytes(body: Body) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        out.extend_from_slice(&chunk);
    }
    out
}

async fn send_bytes(app: &axum::Router, req: Request<Body>) -> (StatusCode, http::HeaderMap, Vec<u8>) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let hdrs = resp.headers().clone();
    let bytes = collect_bytes(resp.into_body()).await;
    (st, hdrs, bytes)
}

async fn send_json(app: &axum::Router, req: Request<Body>) -> (StatusCode, http::HeaderMap, Value) {
    let (st, hdrs, bytes) = send_bytes(app, req).await;
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!("响应非 JSON (status={st}): {}", String::from_utf8_lossy(&bytes))
        })
    };
    (st, hdrs, val)
}

#[test]
fn schema_v1_migrates_losslessly_to_v3() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("legacy.db");

    // 构造旧版 v1 数据库并写入一条用户与媒体库数据
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(INIT_SQL).unwrap();
        conn.execute(
            "INSERT INTO users (id, username, password_hash, is_admin, created_at)
             VALUES ('u1', 'legacy_admin', 'hash', 1, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO libraries (id, name, collection_type, paths_json, prefer_nfo, enable_watch, created_at)
             VALUES ('lib1', '老电影库', 'movies', '[\"/tmp\"]', 1, 0, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    }

    // 用新 Database::open() 自动迁移到 v3
    let db = Database::open(&db_path).unwrap();
    assert_eq!(db.schema_version(), 3);
    assert_eq!(db.get_user_by_username("legacy_admin").unwrap().unwrap().id, "u1");
    assert_eq!(db.get_library("lib1").unwrap().unwrap().name, "老电影库");

    // 确认 v2/v3 表和增量列可正常读写
    let pl = db.create_playlist("u1", "我的清单", None, "video", false).unwrap();
    assert_eq!(pl.name, "我的清单");
    let stats = db.get_playback_stats(7).unwrap();
    assert_eq!(stats.total_plays, 0);
}

#[tokio::test]
async fn plex_interop_acl_collections_probe_and_web_flow() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let lib_a_dir = tmp.path().join("media").join("MoviesA");
    let lib_b_dir = tmp.path().join("media").join("MoviesB");
    let m1_dir = lib_a_dir.join("Dune (2021)");
    let m2_dir = lib_b_dir.join("Secret (2024)");
    fs::create_dir_all(&m1_dir).unwrap();
    fs::create_dir_all(&m2_dir).unwrap();

    // 生成真实测试视频（如果本机存在 ffmpeg）
    let m1_path = m1_dir.join("Dune.2021.1080p.mp4");
    let has_ffmpeg = Command::new("ffmpeg")
        .args([
            "-y",
            "-f", "lavfi", "-i", "color=c=blue:s=320x240:d=2",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=2",
            "-c:v", "libx264", "-pix_fmt", "yuv420p",
            "-c:a", "aac",
            "-shortest",
        ])
        .arg(&m1_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !has_ffmpeg {
        fs::write(&m1_path, b"FAKE_MP4_BYTES_0123456789").unwrap();
    }

    fs::write(
        m1_dir.join("movie.nfo"),
        r#"<movie>
          <title>沙丘</title>
          <year>2021</year>
          <runtime>155</runtime>
          <set><name>沙丘系列</name><overview>维伦纽瓦科幻史诗</overview></set>
        </movie>"#,
    )
    .unwrap();
    fs::write(
        m1_dir.join("Dune.2021.1080p.zh.srt"),
        "1\n00:00:00,500 --> 00:00:01,500\n沙漠星球\n",
    )
    .unwrap();
    fs::write(m1_dir.join("poster.jpg"), b"\xff\xd8\xff\xe0MOCKJPEG").unwrap();
    fs::write(m2_dir.join("Secret.2024.1080p.mp4"), b"SECRET_VIDEO_BYTES").unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    let app = build_app(AppState::new(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths),
        db,
    ));

    // 1. 管理员登录（Plex + Admin）
    let (st, _, plex_auth) = send_json(
        &app,
        Request::post("/api/plex/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "admin123" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let admin_token = plex_auth["token"].as_str().unwrap().to_string();
    let admin_id = plex_auth["user"]["id"].as_str().unwrap().to_string();

    // 2. 创建两个电影库并扫描
    let (st, _, lib_a) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &admin_token)
            .body(Body::from(json!({
                "name": "公开电影",
                "collection_type": "movies",
                "paths": [lib_a_dir.to_string_lossy().to_string()],
                "prefer_nfo": true
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_a_id = lib_a["id"].as_str().unwrap().to_string();

    let (st, _, lib_b) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &admin_token)
            .body(Body::from(json!({
                "name": "私密电影",
                "collection_type": "movies",
                "paths": [lib_b_dir.to_string_lossy().to_string()],
                "prefer_nfo": true
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let lib_b_id = lib_b["id"].as_str().unwrap().to_string();

    let (st, _, scan_job) = send_json(
        &app,
        Request::post("/api/admin/scan")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(scan_job["processed_files"], 2);

    // 3. 验证 NFO <set> 自动生成合集
    let (st, _, cols) = send_json(
        &app,
        Request::get("/api/admin/collections")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cols.as_array().unwrap().len(), 1);
    assert_eq!(cols[0]["name"], "沙丘系列");

    // 4. 创建普通用户，仅授权 lib_a
    let (st, _, guest) = send_json(
        &app,
        Request::post("/api/admin/users")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-emby-token", &admin_token)
            .body(Body::from(json!({
                "username": "guest",
                "password": "password123",
                "is_admin": false,
                "library_ids": [lib_a_id]
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let _guest_id = guest["id"].as_str().unwrap().to_string();

    let (st, _, guest_login) = send_json(
        &app,
        Request::post("/api/plex/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "guest", "password": "password123" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let guest_token = guest_login["token"].as_str().unwrap().to_string();

    // 普通用户仅可见 1 个库
    let (st, _, g_sections) = send_json(
        &app,
        Request::get("/library/sections")
            .header("X-Plex-Token", &guest_token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(g_sections["MediaContainer"]["size"], 1);

    // 普通用户通过 Plex 访问未授权库返回 403
    let (st, _, _) = send_bytes(
        &app,
        Request::get(format!("/library/sections/{lib_b_id}/all"))
            .header("X-Plex-Token", &guest_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. 验证根路径内容协商（浏览器 HTML vs Plex XML/JSON）
    let (st, hdrs, body) = send_bytes(
        &app,
        Request::get("/")
            .header(header::ACCEPT, "text/html")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hdrs.get(header::CONTENT_TYPE).unwrap().to_str().unwrap().contains("text/html"));
    assert!(String::from_utf8_lossy(&body).contains("QnapInfuse"));

    let (st, hdrs, body) = send_bytes(
        &app,
        Request::get("/")
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hdrs.get(header::CONTENT_TYPE).unwrap().to_str().unwrap().contains("application/xml"));
    let xml = String::from_utf8_lossy(&body);
    assert!(xml.contains("<MediaContainer"));
    assert!(xml.contains("transcoderVideo=\"0\""));

    // /video/:/transcode 明确返回 501（纯 Direct Play 零转码）
    let (st, _, _) = send_bytes(
        &app,
        Request::get("/video/:/transcode/universal/start.m3u8")
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED);

    // 6. 查询沙丘条目详情，核对 ffprobe 探测（如果存在 ffmpeg/ffprobe）
    let (st, _, sec_all) = send_json(
        &app,
        Request::get(format!("/library/sections/{lib_a_id}/all"))
            .header("X-Plex-Token", &admin_token)
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let dune = &sec_all["MediaContainer"]["Video"][0];
    let dune_id = dune["ratingKey"].as_str().unwrap().to_string();
    let part_key = dune["Media"][0]["Part"][0]["key"].as_str().unwrap().to_string();
    let file_id = dune["Media"][0]["Part"][0]["id"].as_str().unwrap().to_string();

    if has_ffmpeg {
        let (st, _, detail) = send_json(
            &app,
            Request::get(format!("/api/admin/media/{dune_id}"))
                .header("x-emby-token", &admin_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(detail["files"][0]["probe_status"], "probed");
        assert_eq!(detail["files"][0]["width"], 320);
        assert_eq!(detail["files"][0]["height"], 240);
        // 测试外挂 .srt 纯 Rust 转 .vtt
        let sub_idx = detail["files"][0]["subtitles"][0]["sub_index"].as_i64().unwrap();
        let (st, hdrs, vtt_bytes) = send_bytes(
            &app,
            Request::get(format!("/api/stream/subtitles/{dune_id}/{file_id}/{sub_idx}.vtt?api_key={admin_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(hdrs.get(header::CONTENT_TYPE).unwrap().to_str().unwrap().contains("text/vtt"));
        let vtt_text = String::from_utf8_lossy(&vtt_bytes);
        assert!(vtt_text.starts_with("WEBVTT"));
        assert!(vtt_text.contains("00:00:00.500 --> 00:00:01.500"));
    }

    // 7. Plex /library/parts/... HTTP 206 Range 直连
    let (st, hdrs, chunk) = send_bytes(
        &app,
        Request::get(part_key)
            .header("X-Plex-Token", &admin_token)
            .header(header::RANGE, "bytes=0-15")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert!(hdrs.get(header::CONTENT_RANGE).is_some());
    assert_eq!(chunk.len(), 16);

    // 8. 跨协议互通断言：Plex /:/timeline 上报进度 -> Jellyfin Resume 立即返回相同断点
    let (st, _, _) = send_bytes(
        &app,
        Request::get(format!("/:/timeline?ratingKey={dune_id}&time=120000&duration=600000&state=paused"))
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, resume) = send_json(
        &app,
        Request::get(format!("/Users/{admin_id}/Items/Resume"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(resume["TotalRecordCount"], 1);
    assert_eq!(resume["Items"][0]["Id"], dune_id);
    assert_eq!(
        resume["Items"][0]["UserData"]["PlaybackPositionTicks"],
        120_000i64 * 10_000i64
    );

    // Plex /:/scrobble 标记已看 -> Jellyfin Played == true
    let (st, _, _) = send_bytes(
        &app,
        Request::get(format!("/:/scrobble?key={dune_id}"))
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, jf_detail) = send_json(
        &app,
        Request::get(format!("/Users/{admin_id}/Items/{dune_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(jf_detail["UserData"]["Played"], true);

    // 9. 验证内嵌静态资源、统计与任务接口
    for asset in ["/assets/player.js", "/assets/app.js", "/assets/style.css"] {
        let (st, _, _) = send_bytes(&app, Request::get(asset).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, _, stats) = send_json(
        &app,
        Request::get("/api/admin/stats")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(stats["summary_7d"]["total_plays"].as_i64().unwrap() >= 1);

    let (st, _, tasks) = send_json(
        &app,
        Request::get("/api/admin/tasks")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(tasks.as_array().unwrap().len() >= 3);

    // 10. 无 ffprobe 降级验证
    let tmp2 = TempDir::new().unwrap();
    let paths2 = AppPaths::from_data_dir(tmp2.path().join("data"));
    let cfg2 = paths2.load_or_create_config().unwrap();
    let db2 = Database::open(&paths2.db_path).unwrap();
    let app_no_probe = build_app(AppState::with_probe(
        Arc::new(cfg2),
        Arc::new(paths2),
        db2,
        ProbeManager::new(MediaTools::none()),
    ));
    let (st, _, hz) = send_json(&app_no_probe, Request::get("/healthz").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hz["ffprobe_available"], false);
    assert_eq!(hz["direct_play_only"], true);
}
