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

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::core::probe::{MediaTools, ProbeManager};
use qnap_media_hub::db::schema::INIT_SQL;
use qnap_media_hub::db::Database;

fn disable_online_scrapers(db: &Database) {
    if !db.has_admin_user().unwrap_or(false) {
        db.create_user("admin", "test_admin_pw", true).unwrap();
    }
    let mut s = db.get_settings().unwrap_or_default();
    s.plex_metadata_enabled = false;
    s.enable_public_fallback = false;
    db.save_settings(&s).unwrap();
}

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
fn schema_v1_migrates_losslessly_to_v9() {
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

    // 用新 Database::open() 自动迁移到最新版本
    let db = Database::open(&db_path).unwrap();
    assert_eq!(
        db.schema_version(),
        qnap_media_hub::db::migrations::LATEST_SCHEMA_VERSION
    );
    assert_eq!(db.get_user_by_username("legacy_admin").unwrap().unwrap().id, "u1");
    assert_eq!(db.get_library("lib1").unwrap().unwrap().name, "老电影库");

    // 确认 v2/v3/v4 表和增量列可正常读写
    let pl = db.create_playlist("u1", "我的清单", None, "video", false).unwrap();
    assert_eq!(pl.name, "我的清单");
    let stats = db.get_playback_stats(7).unwrap();
    assert_eq!(stats.total_plays, 0);
    let wh = db.create_webhook("u1", "测试通知", "https://example.com/hook", &[], true).unwrap();
    assert_eq!(wh.name, "测试通知");
    let alert = db.insert_alert("info", "test", "迁移测试", Some("v4 ok")).unwrap();
    assert!(alert.id > 0);
    let prefs = db.get_user_preferences("u1").unwrap();
    assert_eq!(prefs.preferred_audio_language, "zh");
    // 确认 v5 新表 user_media_stream_prefs 可正常查询
    assert!(db.get_stream_pref("u1", "nonexistent-file").unwrap().is_none());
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
        // 保持主测试文件体积大于后续 13.6 步创建的 DuneAlt（28 字节），
        // 确保无 ffmpeg 环境下 split（按 size DESC）拆出的是 DuneAlt 而非原 Dune 文件。
        fs::write(
            &m1_path,
            b"FAKE_MP4_BYTES_0123456789_PRIMARY_DUNE_FILE_PADDING_0123456789AB",
        )
        .unwrap();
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
    disable_online_scrapers(&db);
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
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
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
    assert!(String::from_utf8_lossy(&body).contains("QnapMediaHub"));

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
        Request::get(&part_key)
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
    for asset in [
        "/web",
        "/favicon.ico",
        "/assets/favicon.svg",
        "/assets/player.js",
        "/assets/style.css",
        "/assets/js/icons.js",
        "/assets/js/api.js",
        "/assets/js/media-menu.js",
        "/assets/js/media-detail.js",
        "/assets/js/media.js",
        "/assets/js/settings-status.js",
        "/assets/js/settings-server.js",
        "/assets/js/settings-manage.js",
        "/assets/js/settings-account.js",
        "/assets/js/app.js",
    ] {
        let (st, _, bytes) = send_bytes(&app, Request::get(asset).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "静态资源缺失: {asset}");
        assert!(!bytes.is_empty(), "静态资源为空: {asset}");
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
    assert!(tasks.as_array().unwrap().len() >= 8);

    // 10. 全量管理后台与原生 Plex 管理 API 回归验证
    // 10.1 other 其他视频媒体库创建与扫描
    let other_dir = tmp.path().join("media").join("HomeVideos");
    fs::create_dir_all(&other_dir).unwrap();
    let other_file = other_dir.join("2026_Family_Trip.mp4");
    fs::write(&other_file, b"OTHER_VIDEO_BYTES_123456").unwrap();

    let (st, _, other_lib) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "家庭视频",
                    "collection_type": "other",
                    "paths": [other_dir.to_string_lossy()],
                    "prefer_nfo": false,
                    "auto_collections": false,
                    "hidden_from_home": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let other_lib_id = other_lib["id"].as_str().unwrap().to_string();

    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{other_lib_id}/scan"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, other_items) = send_json(
        &app,
        Request::get(format!("/api/admin/media?library_id={other_lib_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let other_item_id = other_items["items"][0]["id"].as_str().unwrap().to_string();

    // 10.2 元数据编辑、锁定与取消匹配
    let (st, _, edited) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{other_item_id}"))
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "title": "家庭旅行 2026",
                    "tagline": "美好回忆",
                    "metadata_locked": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited["title"], "家庭旅行 2026");
    assert_eq!(edited["metadata_locked"], true);

    let (st, _, unmatched) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{other_item_id}/unmatch"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(unmatched["metadata_locked"], false);

    // 10.3 回收站软删除与清空回收站（auto_empty_trash=false）
    let (st, _, cur_settings) = send_json(
        &app,
        Request::get("/api/admin/settings")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut s_mod = cur_settings.clone();
    s_mod["auto_empty_trash"] = json!(false);
    let (st, _, _) = send_json(
        &app,
        Request::put("/api/admin/settings")
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(s_mod.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    fs::remove_file(&other_file).unwrap();
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{other_lib_id}/scan"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, dash) = send_json(
        &app,
        Request::get("/api/admin/dashboard?days=7")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(dash["trashed_count"].as_i64().unwrap() >= 1);

    let (st, _, trash_res) = send_json(
        &app,
        Request::post(format!("/api/admin/libraries/{other_lib_id}/empty-trash"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(trash_res["removed"].as_i64().unwrap() >= 1);

    // 10.4 已授权设备脱敏展示与撤销
    let (st, _, pt) = send_json(
        &app,
        Request::post(format!("/api/admin/users/{admin_id}/plex-token"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let extra_token = pt["token"].as_str().unwrap().to_string();

    let (st, _, devices) = send_json(
        &app,
        Request::get("/api/admin/devices?scope=all")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let devs = devices.as_array().unwrap();
    assert!(devs.iter().all(|d| !d["token_preview"].as_str().unwrap().contains(&extra_token)));
    let hashed_extra = Database::hash_token(&extra_token);
    let disp_extra = hashed_extra.strip_prefix("sha256:").unwrap_or(&hashed_extra);
    let extra_preview = format!("{}...{}", &disp_extra[..4], &disp_extra[disp_extra.len() - 4..]);
    let plex_dev_id = devs
        .iter()
        .find(|d| d["protocol"] == "plex" && d["token_preview"].as_str() == Some(extra_preview.as_str()))
        .unwrap()["token_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, _, _) = send_json(
        &app,
        Request::delete(format!("/api/admin/devices/{plex_dev_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send_bytes(
        &app,
        Request::get("/library/sections")
            .header("x-plex-token", &extra_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 10.5 Webhook CRUD
    let (st, _, wh) = send_json(
        &app,
        Request::post("/api/admin/webhooks")
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "测试 Hook",
                    "url": "https://example.com/webhook",
                    "events": ["media.play"],
                    "enabled": true
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let wh_id = wh["id"].as_str().unwrap().to_string();
    let (st, _, wh_list) = send_json(
        &app,
        Request::get("/api/admin/webhooks")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wh_list.as_array().unwrap().len(), 1);
    let (st, _, _) = send_json(
        &app,
        Request::delete(format!("/api/admin/webhooks/{wh_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 10.6 故障排除、备份、诊断下载与原生 Plex 管理端点
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/maintenance/optimize-db")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/maintenance/clean-bundles")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &app,
        Request::post("/api/admin/maintenance/backup-db")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, log_bytes) = send_bytes(
        &app,
        Request::get("/api/admin/diagnostics/logs/download")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!log_bytes.is_empty());
    let (st, _, db_bytes) = send_bytes(
        &app,
        Request::get("/api/admin/diagnostics/database/download")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(db_bytes.starts_with(b"SQLite format 3\0"));

    // 原生 Plex /:/prefs、/butler、/activities、/library/optimize、/library/clean/bundles
    let (st, _, prefs) = send_json(
        &app,
        Request::get("/:/prefs")
            .header("x-plex-token", &admin_token)
            .header("accept", "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(prefs["MediaContainer"]["Setting"].as_array().unwrap().len() >= 10);

    let (st, _, _) = send_bytes(
        &app,
        Request::put("/:/prefs?FriendlyName=MyPlexQNAP&GdmEnabled=0")
            .header("x-plex-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    for (method, path) in [
        ("GET", "/butler"),
        ("GET", "/activities"),
        ("GET", "/statistics/bandwidth"),
        ("PUT", "/library/optimize"),
        ("PUT", "/library/clean/bundles"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("x-plex-token", &admin_token)
            .header("accept", "application/json")
            .body(Body::empty())
            .unwrap();
        let (st, _, _) = send_bytes(&app, req).await;
        assert_eq!(st, StatusCode::OK, "Plex 管理端点失败: {method} {path}");
    }

    // 11. 警报查询与清空
    let (st, _, alerts) = send_json(
        &app,
        Request::get("/api/admin/alerts")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!alerts.as_array().unwrap().is_empty());
    let (st, _, _) = send_json(
        &app,
        Request::delete("/api/admin/alerts")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 12. 无 ffprobe 降级验证
    let tmp2 = TempDir::new().unwrap();
    let paths2 = AppPaths::from_data_dir(tmp2.path().join("data"));
    let cfg2 = paths2.load_or_create_config().unwrap();
    let db2 = Database::open(&paths2.db_path).unwrap();
    disable_online_scrapers(&db2);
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

    // 13. 单媒体管理全生命周期 E2E（字段锁编辑/刷新/分析/字幕上传/ASS转VTT/流选择/XML/多版本合并拆分/批量）
    let (st, _, detail_before) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{dune_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let dune_file_id = detail_before["files"][0]["id"].as_str().unwrap().to_string();

    // 13.1 编辑带字段锁 + Labels + 首映日期 + 演员
    let (st, _, edited) = send_json(
        &app,
        Request::put(format!("/api/admin/media/{dune_id}"))
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "title": "沙丘·锁定标题",
                    "tagline": "恐惧是思维的杀手",
                    "labels": ["4K珍藏", "科幻"],
                    "locked_fields": ["title"],
                    "people": [{ "name": "丹尼斯·维伦纽瓦", "role": null, "person_type": "Director" }],
                    "item_prefs": { "preferred_audio_language": "en" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited["title"], "沙丘·锁定标题");
    assert_eq!(edited["locked_fields"][0], "title");
    assert_eq!(edited["labels"][0], "4K珍藏");

    // 13.2 单条目刷新元数据（验证 locked_fields 中的 title 不被覆盖）
    let (st, _, refreshed) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/refresh"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(refreshed["title"], "沙丘·锁定标题");

    // 13.3 上传 ASS 外挂字幕 -> 转 WebVTT -> 改属性 -> 下载 -> 设为默认流 -> 验证 Plex XML selected="1"
    let ass_bytes = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,{\\an8}你好沙丘\n";
    let (st, _, uploaded_sub) = send_json(
        &app,
        Request::post(format!(
            "/api/admin/media/{dune_id}/files/{dune_file_id}/subtitles/upload?filename=dune.zh.ass&language=zh&title=特效中字&default=1"
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::from(ass_bytes))
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ass_idx = uploaded_sub["sub_index"].as_i64().unwrap() as i32;

    let (st, _, vtt_ass) = send_bytes(
        &app,
        Request::get(format!("/api/stream/subtitles/{dune_id}/{dune_file_id}/{ass_idx}.vtt"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let vtt_ass_str = String::from_utf8_lossy(&vtt_ass);
    assert!(vtt_ass_str.contains("00:00:01.000 --> 00:00:03.500"));
    assert!(vtt_ass_str.contains("你好沙丘"));
    assert!(!vtt_ass_str.contains("\\an8"));

    let (st, _, _) = send_json(
        &app,
        Request::put(format!(
            "/api/admin/media/{dune_id}/files/{dune_file_id}/subtitles/{ass_idx}"
        ))
        .header("x-emby-token", &admin_token)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "title": "精校特效中字", "is_forced": true }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, hdrs, dl_sub) = send_bytes(
        &app,
        Request::get(format!(
            "/api/admin/media/{dune_id}/files/{dune_file_id}/subtitles/{ass_idx}/download"
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hdrs
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("attachment"));
    assert!(!dl_sub.is_empty());

    // Plex 原生 PUT /library/parts/{part_id}?subtitleStreamID=...
    let (st, _, _) = send_bytes(
        &app,
        Request::put(format!(
            "/library/parts/{dune_file_id}?subtitleStreamID={ass_idx}"
        ))
        .header("X-Plex-Token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, xml_bytes) = send_bytes(
        &app,
        Request::get(format!("/api/admin/media/{dune_id}/xml"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let xml_str = String::from_utf8_lossy(&xml_bytes);
    assert!(xml_str.contains("selected=\"1\""));

    // 删除上传的外挂字幕并清理磁盘文件
    let (st, _, _) = send_json(
        &app,
        Request::delete(format!(
            "/api/admin/media/{dune_id}/files/{dune_file_id}/subtitles/{ass_idx}?delete_file=true"
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 13.4 海报候选与本地 PNG 上传
    let (st, _, cands) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{dune_id}/artwork/candidates"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cands["posters"].is_array());

    // 最小有效 1x1 PNG
    let tiny_png: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
        0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
        0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
        0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let (st, _, up_art) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/artwork/upload?image_type=primary"))
            .header("x-emby-token", &admin_token)
            .body(Body::from(tiny_png))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(up_art["ok"], true);

    // 13.5 剧集/单集递归已看/未看 + 观看记录 + 重置进度 + Plex 原生 related/analyze/refresh
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/watched"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/reset-progress"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{dune_id}/history"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // 13.5b 验证 Plex /library/metadata/{id} 输出 Director / Role 等演职员节点
    let (st, _, meta_json) = send_json(
        &app,
        Request::get(format!("/library/metadata/{dune_id}"))
            .header("X-Plex-Token", &admin_token)
            .header("Accept", "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let md_node = &meta_json["MediaContainer"]["Video"][0];
    assert!(
        md_node["Director"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["tag"] == "丹尼斯·维伦纽瓦"),
        "Plex Metadata 应包含 Director 节点: {md_node}"
    );
    let (st, _, meta_xml) = send_bytes(
        &app,
        Request::get(format!("/library/metadata/{dune_id}"))
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let xml_text = String::from_utf8_lossy(&meta_xml);
    assert!(xml_text.contains("<Director tag=\"丹尼斯·维伦纽瓦\""), "XML 应含 Director: {xml_text}");

    // 13.5c 验证 Plex /library/sections/{id}/all?director=... 筛选
    let dune_lib = detail_before["item"]["library_id"].as_str().unwrap();
    let (st, _, by_dir) = send_json(
        &app,
        Request::get(format!(
            "/library/sections/{dune_lib}/all?director={}",
            urlencoding::encode("丹尼斯·维伦纽瓦")
        ))
        .header("X-Plex-Token", &admin_token)
        .header("Accept", "application/json")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_dir["MediaContainer"]["totalSize"], 1);
    assert_eq!(by_dir["MediaContainer"]["Video"][0]["ratingKey"], dune_id);
    for (m, p) in [
        ("GET", format!("/library/metadata/{dune_id}/related")),
        ("PUT", format!("/library/metadata/{dune_id}/analyze")),
        ("PUT", format!("/library/metadata/{dune_id}/refresh")),
    ] {
        let req = Request::builder()
            .method(m)
            .uri(p.clone())
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap();
        let (st, _, _) = send_bytes(&app, req).await;
        assert_eq!(st, StatusCode::OK, "Plex 单媒体端点失败: {m} {p}");
    }

    // 13.6 同库双电影文件：merge -> 验证 2 文件 -> split -> 验证拆出 2 条目 -> delete_media_file
    let dune_alt_dir = m1_dir.parent().unwrap().join("DuneAlt (2021)");
    fs::create_dir_all(&dune_alt_dir).unwrap();
    fs::write(
        dune_alt_dir.join("DuneAlt.2021.2160p.mp4"),
        b"FAKE_4K_MP4_BYTES_9876543210",
    )
    .unwrap();
    let (st, _, _) = send_json(
        &app,
        Request::post(format!(
            "/api/admin/libraries/{}/scan",
            detail_before["item"]["library_id"].as_str().unwrap()
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, _, lib_movies) = send_json(
        &app,
        Request::get(format!(
            "/api/admin/media?library_id={}&types=Movie",
            detail_before["item"]["library_id"].as_str().unwrap()
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    let alt_id = lib_movies["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"].as_str() != Some(dune_id.as_str()))
        .expect("应扫描到第二个测试电影")
        ["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, _, merged) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/merge"))
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "item_ids": [alt_id] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(merged["ok"], true);

    let (st, _, merged_detail) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{dune_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(merged_detail["files"].as_array().unwrap().len(), 2);

    let (st, _, split_res) = send_json(
        &app,
        Request::post(format!("/api/admin/media/{dune_id}/split"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let split_created = split_res["created"].as_array().unwrap();
    assert_eq!(split_created.len(), 1);
    let split_id = split_created[0]["id"].as_str().unwrap().to_string();

    let (st, _, split_detail) = send_json(
        &app,
        Request::get(format!("/api/admin/media/{split_id}"))
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let split_file_id = split_detail["files"][0]["id"].as_str().unwrap().to_string();

    let (st, _, del_file_res) = send_json(
        &app,
        Request::delete(format!(
            "/api/admin/media/{split_id}/files/{split_file_id}?delete_file=false"
        ))
        .header("x-emby-token", &admin_token)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_file_res["ok"], true);
    assert_eq!(del_file_res["item_deleted"], true);

    // 批量标记（使用当前仍存在的电影库条目）
    let (st, _, batch_res) = send_json(
        &app,
        Request::post("/api/admin/media/batch")
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "action": "mark_unplayed", "item_ids": [dune_id] }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(batch_res["processed"], 1);

    // 13.7 Plex 原生下载头 ?download=1
    let (st, hdrs, _) = send_bytes(
        &app,
        Request::get(format!("{part_key}?download=1"))
            .header("X-Plex-Token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hdrs
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("attachment"));

    // 13.8 在线字幕搜索 API 配置持久化 + Admin/Plex 搜索端点连通与过期候选防护
    let (st, _, cur_settings) = send_json(
        &app,
        Request::get("/api/admin/settings")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut updated_settings = cur_settings.clone();
    updated_settings["opensubtitles_api_key"] = json!("");
    updated_settings["assrt_token"] = json!("");
    let (st, _, saved_settings) = send_json(
        &app,
        Request::put("/api/admin/settings")
            .header("x-emby-token", &admin_token)
            .header("content-type", "application/json")
            .body(Body::from(updated_settings.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(saved_settings.get("opensubtitles_api_key").is_some());
    assert!(saved_settings.get("assrt_token").is_some());

    // 下载不存在/过期 candidate_id 必须被服务端拒绝（防 SSRF）
    let (st, _, _) = send_json(
        &app,
        Request::post(format!(
            "/api/admin/media/{dune_id}/files/{dune_file_id}/subtitles/download-online"
        ))
        .header("x-emby-token", &admin_token)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "candidate_id": "invalid-id" }).to_string()))
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
}
