use std::fs;
use std::sync::Arc;

use axum::body::Body;
use futures_util::StreamExt;
use http::{header, Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::core::subtitle_pack::parse_zip_entries_from_bytes;
use qnap_media_hub::db::{Database, ExternalSubtitleRecord, MediaFileRecord, MediaItemRecord};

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

async fn send_json(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let (st, _, bytes) = send_bytes(app, req).await;
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (st, val)
}

fn disable_online_scrapers(db: &Database) {
    let mut s = db.get_settings().unwrap_or_default();
    s.plex_metadata_enabled = false;
    s.enable_public_fallback = false;
    db.save_settings(&s).unwrap();
}

fn make_movie(id: &str, lib_id: &str, title: &str) -> MediaItemRecord {
    let now = qnap_media_hub::db::now_iso();
    MediaItemRecord {
        id: id.to_string(),
        library_id: lib_id.to_string(),
        parent_id: Some(lib_id.to_string()),
        series_id: None,
        item_type: "Movie".to_string(),
        title: title.to_string(),
        original_title: None,
        sort_title: title.to_ascii_lowercase(),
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
        genres: vec![if lib_id.contains("sec") { "SecretGenre".into() } else { "PublicGenre".into() }],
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
    }
}

#[tokio::test]
async fn security_acl_idor_traversal_ssrf_and_auth_hardening() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let pub_dir = tmp.path().join("media").join("public");
    let sec_dir = tmp.path().join("media").join("secret");
    fs::create_dir_all(&pub_dir).unwrap();
    fs::create_dir_all(&sec_dir).unwrap();

    let pub_vid = pub_dir.join("Public.2024.mp4");
    let sec_vid = sec_dir.join("Secret.2024.mp4");
    let pub_sub = pub_dir.join("Public.2024.zh.srt");
    let sec_sub = sec_dir.join("Secret.2024.zh.srt");
    fs::write(&pub_vid, b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ").unwrap();
    fs::write(&sec_vid, b"TOP_SECRET_VIDEO").unwrap();
    fs::write(&pub_sub, b"1\n00:00:00,000 --> 00:00:02,000\nPublic Sub\n").unwrap();
    fs::write(&sec_sub, b"1\n00:00:00,000 --> 00:00:02,000\nSecret Sub\n").unwrap();

    let paths = AppPaths::from_data_dir(&data_dir);
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    disable_online_scrapers(&db);

    let lib_pub = db
        .create_library("公开库", "movies", &[pub_dir.to_string_lossy().to_string()], false)
        .unwrap();
    let lib_sec = db
        .create_library("私密库", "movies", &[sec_dir.to_string_lossy().to_string()], false)
        .unwrap();

    let pub_item = make_movie("item-pub", &lib_pub.id, "Public Movie");
    let sec_item = make_movie("item-sec", &lib_sec.id, "Secret Movie");
    db.upsert_media_item(&pub_item).unwrap();
    db.upsert_media_item(&sec_item).unwrap();

    let now = qnap_media_hub::db::now_iso();
    db.upsert_media_file(&MediaFileRecord {
        id: "file-pub".into(),
        item_id: "item-pub".into(),
        path: pub_vid.to_string_lossy().to_string(),
        size: 36,
        mtime_ms: 1000,
        container: "mp4".into(),
        version_label: None,
        fingerprint: "36:1000".into(),
        probe_status: "lightweight".into(),
        duration_ms: Some(10_000),
        bitrate: None,
        video_codec: Some("h264".into()),
        audio_codec: Some("aac".into()),
        width: Some(1920),
        height: Some(1080),
        chapters_json: "[]".into(),
        probed_at: None,
        last_seen_at: now.clone(),
    })
    .unwrap();
    db.upsert_media_file(&MediaFileRecord {
        id: "file-sec".into(),
        item_id: "item-sec".into(),
        path: sec_vid.to_string_lossy().to_string(),
        size: 16,
        mtime_ms: 1000,
        container: "mp4".into(),
        version_label: None,
        fingerprint: "16:1000".into(),
        probe_status: "lightweight".into(),
        duration_ms: Some(10_000),
        bitrate: None,
        video_codec: Some("h264".into()),
        audio_codec: Some("aac".into()),
        width: Some(1920),
        height: Some(1080),
        chapters_json: "[]".into(),
        probed_at: None,
        last_seen_at: now,
    })
    .unwrap();
    db.insert_external_subtitle(
        "file-pub",
        &ExternalSubtitleRecord {
            sub_index: 1,
            path: pub_sub.to_string_lossy().to_string(),
            format: "srt".into(),
            language: Some("zh-CN".into()),
            title: Some("中文字幕".into()),
            is_forced: false,
            is_default: true,
            size: 40,
            mtime_ms: 1000,
        },
    )
    .unwrap();
    db.insert_external_subtitle(
        "file-sec",
        &ExternalSubtitleRecord {
            sub_index: 1,
            path: sec_sub.to_string_lossy().to_string(),
            format: "srt".into(),
            language: Some("zh-CN".into()),
            title: Some("私密字幕".into()),
            is_forced: false,
            is_default: true,
            size: 40,
            mtime_ms: 1000,
        },
    )
    .unwrap();

    // 管理员 & 受限普通用户
    let admin = db.create_user("admin", "test_admin_pw", true).unwrap();
    let guest = db.create_user("guest", "guest123", false).unwrap();
    db.set_user_library_permissions(&guest.id, std::slice::from_ref(&lib_pub.id))
        .unwrap();
    let admin_pl = db
        .create_playlist(&admin.id, "Admin Private", None, "video", false)
        .unwrap();

    let app = build_app(AppState::new(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths),
        db.clone(),
    ));

    // 登录管理员与普通用户
    let (st, admin_login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "admin", "password": "test_admin_pw" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let admin_token = admin_login["token"].as_str().unwrap().to_string();

    let (st, guest_login) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "guest", "password": "guest123" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let guest_token = guest_login["token"].as_str().unwrap().to_string();

    // 1. 字幕上传 language 路径穿越被拒绝
    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/media/item-pub/files/file-pub/subtitles/upload?filename=test.srt&language=../../evil")
            .header("x-emby-token", &admin_token)
            .body(Body::from("1\n00:00:00,000 --> 00:00:01,000\nHi\n"))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. 敏感目录 & DATA_DIR 禁止浏览/建库
    let (st, _) = send_json(
        &app,
        Request::get("/api/admin/fs?path=/etc")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/libraries")
            .header("x-emby-token", &admin_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "bad",
                    "collection_type": "movies",
                    "paths": [data_dir.to_string_lossy()]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. 跨条目 file_id 字幕 IDOR 被拒绝
    let (st, _) = send_json(
        &app,
        Request::get("/api/stream/subtitles/item-pub/file-sec/1.vtt")
            .header("x-emby-token", &guest_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = send_json(
        &app,
        Request::get("/api/admin/media/item-pub/files/file-sec/subtitles")
            .header("x-emby-token", &guest_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. 批量 add_playlist 越权修改他人私有播放列表被拒绝
    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/media/batch")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "action": "add_playlist",
                    "target_id": admin_pl.id,
                    "item_ids": ["item-pub"]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Jellyfin GET /Users/{admin_id} 越权 & /photo/:/transcode 未鉴权被拒绝
    let (st, _) = send_json(
        &app,
        Request::get(format!("/Users/{}", admin.id))
            .header("x-emby-token", &guest_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Request::get("/photo/:/transcode?url=/library/metadata/item-sec/thumb&width=300&height=450")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 6. Webhook 普通用户越权被拒 & 管理员内网 SSRF 被拒
    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/webhooks")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": "https://example.com/h", "events": [] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/webhooks")
            .header("x-emby-token", &admin_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": "http://127.0.0.1:80/hook", "events": [] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 7. 最后一个管理员禁止自降权
    let (st, _) = send_json(
        &app,
        Request::put(format!("/api/admin/users/{}", admin.id))
            .header("x-emby-token", &admin_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "is_admin": false }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 8. HTTP Range 边界（开放尾 / 后缀 / HEAD / ETag 304）
    let (st, hdrs, body) = send_bytes(
        &app,
        Request::get("/Videos/item-pub/stream?static=true")
            .header("x-emby-token", &guest_token)
            .header(header::RANGE, "bytes=10-")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&body, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    let etag = hdrs.get(header::ETAG).unwrap().to_str().unwrap().to_string();

    let (st, _, body) = send_bytes(
        &app,
        Request::get("/Videos/item-pub/stream?static=true")
            .header("x-emby-token", &guest_token)
            .header(header::RANGE, "bytes=-6")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&body, b"UVWXYZ");

    let (st, _, body) = send_bytes(
        &app,
        Request::get("/Videos/item-pub/stream?static=true")
            .header("x-emby-token", &guest_token)
            .header(header::IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());

    // 9. 改密后旧 Token 自动失效
    let (st, guest_login2) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "guest", "password": "guest123" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let guest_old_token = guest_login2["token"].as_str().unwrap().to_string();

    let (st, _) = send_json(
        &app,
        Request::put("/api/admin/password")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "old_password": "guest123", "new_password": "newpass123" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _) = send_json(
        &app,
        Request::get("/api/admin/account")
            .header("x-emby-token", &guest_old_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 10. 连续登录失败触发 429 限流
    for _ in 0..15 {
        let (st, _) = send_json(
            &app,
            Request::post("/api/admin/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "username": "brute", "password": "wrong" }).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "username": "brute", "password": "wrong" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // 11. 损坏 ZIP 解析明确报错
    assert!(parse_zip_entries_from_bytes(b"NOT_A_ZIP_ARCHIVE").is_err());

    // 12. Pass-the-Hash 防护：直接将库内存储的 sha256:... 哈希作为 Token 提交必须返回 401
    let stored_hash: String = {
        let conn = rusqlite::Connection::open(db.db_path()).unwrap();
        conn.query_row(
            "SELECT token FROM access_tokens WHERE token LIKE 'sha256:%' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert!(stored_hash.starts_with("sha256:"));
    let (st, _) = send_json(
        &app,
        Request::get("/api/admin/account")
            .header("x-emby-token", &stored_hash)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 13. 短期下载票据：免长期 Token 流式下载原片、防跨资源重放与权限隔离
    let (st, ticket_res) = send_json(
        &app,
        Request::post("/api/admin/download-ticket")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "kind": "media_file",
                    "item_id": "item-pub",
                    "file_id": "file-pub"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ticket = ticket_res["ticket"].as_str().unwrap().to_string();
    assert!(!ticket.is_empty());

    // 仅凭票据（不带 X-Emby-Token）即可下载该文件
    let (st, _, body) = send_bytes(
        &app,
        Request::get(format!(
            "/api/admin/media/item-pub/files/file-pub/download?ticket={ticket}"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(&body, b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ");

    // 跨条目/跨端点复用票据必须返回 401
    let (st, _) = send_json(
        &app,
        Request::get(format!(
            "/api/admin/media/item-sec/files/file-sec/download?ticket={ticket}"
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _) = send_json(
        &app,
        Request::get(format!("/api/admin/updater/download?ticket={ticket}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 普通用户申请无权访问的私密库文件或管理员更新包票据必须 403
    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/download-ticket")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "kind": "media_file",
                    "item_id": "item-sec",
                    "file_id": "file-sec"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = send_json(
        &app,
        Request::post("/api/admin/download-ticket")
            .header("x-emby-token", &guest_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "kind": "updater_package" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 14. save_settings 拒绝非法 URL 协议，且 test_remote 拦截内网回环 SSRF
    let mut bad_settings = db.get_settings().unwrap();
    bad_settings.public_url = "file:///etc/passwd".to_string();
    let (st, _) = send_json(
        &app,
        Request::put("/api/admin/settings")
            .header("x-emby-token", &admin_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_string(&bad_settings).unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let mut local_settings = db.get_settings().unwrap();
    local_settings.public_url = "http://127.0.0.1:80".to_string();
    db.save_settings(&local_settings).unwrap();
    let (st, remote_res) = send_json(
        &app,
        Request::post("/api/admin/network/test-remote")
            .header("x-emby-token", &admin_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(remote_res["public_check"]["reachable"], false);
    assert!(remote_res["public_check"]["error"]
        .as_str()
        .is_some_and(|e| e.contains("禁止访问私网/回环地址")));
}
