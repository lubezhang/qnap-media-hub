use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::core::updater::compute_qpkg_encrypt_checksum;
use qnap_media_hub::db::Database;

mod body_util {
    use axum::body::Body;
    use futures_util::StreamExt;
    pub async fn collect(body: Body) -> Vec<u8> {
        let mut out = Vec::new();
        let mut s = body.into_data_stream();
        while let Some(Ok(chunk)) = s.next().await {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

#[derive(Clone)]
struct MockGhState {
    qpkg_bytes: Vec<u8>,
    sha_text: String,
    asset_name: String,
    asset_size: u64,
    base_url: Arc<Mutex<String>>,
}

fn build_mock_qpkg(size_body: usize) -> (Vec<u8>, String) {
    let mut data = b"#!/bin/sh\necho Mock QNAP QPKG\nexit 10\n".to_vec();
    data.resize(size_body.max(512), b'Q');
    let total_size = (data.len() + 100) as u64;
    let cs = compute_qpkg_encrypt_checksum(total_size);
    let mut tail = vec![b' '; 100];
    tail[40..50].copy_from_slice(cs.as_bytes());
    tail[90..100].copy_from_slice(b"QNAPQPKG  ");
    data.extend_from_slice(&tail);
    let sha = hex::encode(Sha256::digest(&data));
    (data, sha)
}

async fn mock_release_handler(State(ms): State<MockGhState>) -> impl IntoResponse {
    let base = ms.base_url.lock().unwrap().clone();
    axum::Json(json!({
        "tag_name": "v9.9.9",
        "name": "QnapMediaHub v9.9.9",
        "prerelease": false,
        "draft": false,
        "published_at": "2026-12-24T03:00:00Z",
        "html_url": format!("{base}/releases/v9.9.9"),
        "body": "Mock release notes for updater e2e test",
        "assets": [
            {
                "name": ms.asset_name,
                "size": ms.asset_size,
                "browser_download_url": format!("{base}/download/{}", ms.asset_name)
            },
            {
                "name": "SHA256SUMS.txt",
                "size": ms.sha_text.len() as u64,
                "browser_download_url": format!("{base}/download/SHA256SUMS.txt")
            }
        ]
    }))
}

async fn mock_download_handler(
    State(ms): State<MockGhState>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if name == "SHA256SUMS.txt" {
        return (StatusCode::OK, ms.sha_text.clone()).into_response();
    }
    if name == ms.asset_name {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, ms.qpkg_bytes.len())
            .body(Body::from(ms.qpkg_bytes.clone()))
            .unwrap();
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn start_mock_github(
    asset_name: &str,
    qpkg_bytes: Vec<u8>,
    sha_text: String,
    declared_size: u64,
) -> (String, tokio::task::JoinHandle<()>) {
    let base_holder = Arc::new(Mutex::new(String::new()));
    let state = MockGhState {
        qpkg_bytes,
        sha_text,
        asset_name: asset_name.to_string(),
        asset_size: declared_size,
        base_url: base_holder.clone(),
    };
    let router = Router::new()
        .route(
            "/repos/{owner}/{repo}/releases/latest",
            get(mock_release_handler),
        )
        .route("/download/{name}", get(mock_download_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    *base_holder.lock().unwrap() = base_url.clone();

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (base_url, handle)
}

async fn login_admin(app: &Router) -> String {
    let req = Request::post("/api/admin/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "username": "admin", "password": "test_admin_pw" }).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = body_util::collect(resp.into_body()).await;
    let val: Value = serde_json::from_slice(&bytes).unwrap();
    val["token"].as_str().unwrap().to_string()
}

async fn create_regular_user_token(app: &Router, admin_tok: &str) -> String {
    let req = Request::post("/api/admin/users")
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Emby-Token", admin_tok)
        .body(Body::from(
            json!({ "username": "viewer", "password": "viewer123", "is_admin": false }).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let req = Request::post("/api/admin/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "username": "viewer", "password": "viewer123" }).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = body_util::collect(resp.into_body()).await;
    let val: Value = serde_json::from_slice(&bytes).unwrap();
    val["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn updater_check_download_verify_and_auth() {
    let asset_name = "QnapMediaHub_9.9.9_arm_64.qpkg";
    let (qpkg_bytes, sha) = build_mock_qpkg(4096);
    let sha_text = format!("{sha}  {asset_name}\n");
    let (mock_url, mock_task) =
        start_mock_github(asset_name, qpkg_bytes.clone(), sha_text, qpkg_bytes.len() as u64).await;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let state = AppState::new(Arc::new(AppConfig { port: 8620, ..cfg }), Arc::new(paths.clone()), db);
    state.updater.set_api_base_override(Some(mock_url));
    let app = build_app(state);

    let admin_tok = login_admin(&app).await;
    let viewer_tok = create_regular_user_token(&app, &admin_tok).await;

    // 1. 非管理员访问被拒绝 (403)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/check")
                .header("X-Emby-Token", &viewer_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. 管理员检查更新并识别新版本
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/check")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(val["update_available"], true);
    assert_eq!(val["latest_release"]["version"], "9.9.9");
    assert_eq!(val["latest_release"]["asset_name"], asset_name);

    // 2.1 检查更新后应写入 updater.log
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/admin/updater/log?lines=50")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let log_val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    let log_text = log_val["log"].as_str().unwrap_or("");
    assert!(log_text.contains("Checked updates"), "expected check log entry, got: {log_text}");
    assert!(log_text.contains("9.9.9"), "expected version in check log entry, got: {log_text}");

    // 3. 同步下载并执行 4 重校验
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/install")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(
                    json!({ "download_only": true, "sync": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(val["phase"], "ready");
    assert_eq!(val["downloaded_file"], asset_name);
    assert_eq!(val["downloaded_sha256"], sha);

    // 3.1 下载并校验后 updater.log 应包含 Verified 记录
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/admin/updater/log?lines=50")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let log_val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    let log_text = log_val["log"].as_str().unwrap_or("");
    assert!(log_text.contains("Verified"), "expected Verified log entry, got: {log_text}");
    assert!(log_text.contains(asset_name), "expected asset name in Verified log entry, got: {log_text}");

    // 4. 下载接口返回完全一致的字节
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/admin/updater/download")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let dl_bytes = body_util::collect(resp.into_body()).await;
    assert_eq!(dl_bytes, qpkg_bytes);

    // 5. 更新策略设置持久化
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/admin/settings")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut settings: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    settings["update_channel"] = json!("prerelease");
    settings["auto_update_install"] = json!(true);
    settings["update_check_interval_hours"] = json!(12);
    settings["update_github_repo"] = json!("evil/custom-repo");
    settings["update_github_proxy"] = json!("https://gh-proxy.org/");

    let resp = app
        .clone()
        .oneshot(
            Request::put("/api/admin/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(settings.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let saved: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(saved["update_channel"], "prerelease");
    assert_eq!(saved["auto_update_install"], true);
    assert_eq!(saved["update_check_interval_hours"], 12);
    assert_eq!(saved["update_github_repo"], "lubezhang/qnap-media-hub");
    assert_eq!(saved["update_github_proxy"], "https://gh-proxy.org/");

    // 非法镜像前缀协议必须被拒绝 (400)
    let mut bad_mirror_settings = saved.clone();
    bad_mirror_settings["update_github_proxy"] = json!("ftp://bad-mirror.example.com/");
    let resp = app
        .clone()
        .oneshot(
            Request::put("/api/admin/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(bad_mirror_settings.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 6. /healthz 暴露 build_version
    let resp = app
        .clone()
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hz: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert!(hz["build_version"].as_str().is_some());
    assert!(hz["started_at"].as_str().is_some_and(|s| !s.is_empty()));

    mock_task.abort();
}

#[tokio::test]
async fn updater_rejects_bad_sha256_and_cleans_part_file() {
    let asset_name = "QnapMediaHub_9.9.9.2_arm_64.qpkg";
    let (qpkg_bytes, _real_sha) = build_mock_qpkg(2048);
    let bad_sha_text = format!("{}  {asset_name}\n", "0".repeat(64));
    let (mock_url, mock_task) =
        start_mock_github(asset_name, qpkg_bytes.clone(), bad_sha_text, qpkg_bytes.len() as u64)
            .await;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let state = AppState::new(Arc::new(AppConfig { port: 8620, ..cfg }), Arc::new(paths.clone()), db);
    state.updater.set_api_base_override(Some(mock_url));
    let app = build_app(state);

    let admin_tok = login_admin(&app).await;

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/install")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(
                    json!({ "download_only": true, "sync": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);

    let part_file = paths.tmp_dir.join("updates").join(format!("{asset_name}.part"));
    let final_file = paths.tmp_dir.join("updates").join(asset_name);
    assert!(!part_file.exists(), ".part file must be deleted on checksum failure");
    assert!(!final_file.exists(), "invalid package must not be promoted");

    mock_task.abort();
}

#[tokio::test]
async fn updater_rejects_corrupted_qpkg_tail() {
    let asset_name = "QnapMediaHub_9.9.9.3_arm_64.qpkg";
    let (mut qpkg_bytes, _sha) = build_mock_qpkg(2048);
    // 故意篡改尾标并重新计算 SHA256，验证 QPKG 尾标校验独立生效
    let last = qpkg_bytes.len() - 1;
    qpkg_bytes[last] = b'!';
    let sha_of_corrupt = hex::encode(Sha256::digest(&qpkg_bytes));
    let sha_text = format!("{sha_of_corrupt}  {asset_name}\n");
    let (mock_url, mock_task) =
        start_mock_github(asset_name, qpkg_bytes.clone(), sha_text, qpkg_bytes.len() as u64).await;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let state = AppState::new(Arc::new(AppConfig { port: 8620, ..cfg }), Arc::new(paths.clone()), db);
    state.updater.set_api_base_override(Some(mock_url));
    let app = build_app(state);

    let admin_tok = login_admin(&app).await;

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/install")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(
                    json!({ "download_only": true, "sync": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);

    let body = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(body.contains("尾标"), "expected tail check failure, got: {body}");

    mock_task.abort();
}

fn build_mock_qpkg_with_meta(size_body: usize, qpkg_name: &str, qpkg_ver: &str) -> Vec<u8> {
    let mut data = b"#!/bin/sh\necho Mock QNAP QPKG\nexit 10\n".to_vec();
    data.resize(size_body.max(512), b'Q');
    let total_size = (data.len() + 100) as u64;
    let cs = compute_qpkg_encrypt_checksum(total_size);
    let mut tail = vec![b' '; 100];
    tail[40..50].copy_from_slice(cs.as_bytes());
    let nb = qpkg_name.as_bytes();
    tail[60..60 + nb.len().min(20)].copy_from_slice(&nb[..nb.len().min(20)]);
    let vb = qpkg_ver.as_bytes();
    tail[80..80 + vb.len().min(10)].copy_from_slice(&vb[..vb.len().min(10)]);
    tail[90..100].copy_from_slice(b"QNAPQPKG  ");
    data.extend_from_slice(&tail);
    data
}

#[tokio::test]
async fn updater_manual_upload_checks_version_and_integrity() {
    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let state = AppState::new(Arc::new(AppConfig { port: 8620, ..cfg }), Arc::new(paths.clone()), db);
    let app = build_app(state);

    let admin_tok = login_admin(&app).await;
    let viewer_tok = create_regular_user_token(&app, &admin_tok).await;

    let pkg_up = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "9.9.9");
    let pkg_same = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "1.0.0");
    let pkg_old = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "0.9.0");
    let pkg_other = build_mock_qpkg_with_meta(1024, "PlexMediaServer", "9.9.9");
    let pkg_mismatch = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "1.0.0");
    let mut pkg_corrupt = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "9.9.9");
    let last = pkg_corrupt.len() - 1;
    pkg_corrupt[last] = b'!';

    // 1. 非管理员上传被拒绝 (403)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_9.9.9_arm_64.qpkg&download_only=true")
                .header("X-Emby-Token", &viewer_tok)
                .body(Body::from(pkg_up.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. 合法高版本上传通过 (200)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_9.9.9_arm_64.qpkg&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_up))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(val["phase"], "ready");
    assert_eq!(val["uploaded_version"], "9.9.9");
    assert_eq!(val["version_relation"], "upgrade");

    let log_resp = app
        .clone()
        .oneshot(
            Request::get("/api/admin/updater/log?lines=50")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(log_resp.status(), StatusCode::OK);
    let log_val: Value = serde_json::from_slice(&body_util::collect(log_resp.into_body()).await).unwrap();
    assert!(log_val["log"].as_str().unwrap_or("").contains("Manual upload verified"));

    // 3. 同版本默认拦截 (400) 并清理 .part
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_1.0.0_arm_64.qpkg&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_same))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let msg = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(msg.contains("相同"), "expected same-version rejection, got: {msg}");
    assert!(!paths.tmp_dir.join("updates").join("QnapMediaHub_1.0.0_arm_64.qpkg.part").exists());

    // 4. 低版本默认拦截 (400)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_0.9.0_arm_64.qpkg&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_old.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let msg = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(msg.contains("低于"), "expected downgrade rejection, got: {msg}");

    // 5. 显式允许降级时低版本通过 (200)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_0.9.0_arm_64.qpkg&allow_downgrade=true&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_old))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(val["version_relation"], "downgrade");

    // 6. 包标识不匹配被拒绝 (400)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_9.9.9_arm_64.qpkg&allow_downgrade=true&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_other))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let msg = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(msg.contains("不属于 QnapMediaHub"), "expected wrong-pkg rejection, got: {msg}");

    // 7. 文件名版本与包内版本不一致被拒绝 (400)
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_9.9.9_arm_64.qpkg&allow_downgrade=true&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_mismatch))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let msg = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(msg.contains("不一致"), "expected version-mismatch rejection, got: {msg}");

    // 8. 损坏更新包被拒绝 (400) 并清理 .part
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/upload?filename=QnapMediaHub_9.9.9_arm_64.qpkg&download_only=true")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(pkg_corrupt))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(!paths.tmp_dir.join("updates").join("QnapMediaHub_9.9.9_arm_64.qpkg.part").exists());

    // 9. 客户端上传中途断连（Future 被 Drop）必须自动释放 busy 锁并清理 .part，不能永久 409
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(1);
    tx.send(Ok(axum::body::Bytes::from_static(b"partial-chunk")))
        .await
        .unwrap();
    let hanging_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|v| (v, rx))
    });
    let upload_fut = app.clone().oneshot(
        Request::post(
            "/api/admin/updater/upload?filename=QnapMediaHub_8.8.8_arm_64.qpkg&download_only=true",
        )
        .header("X-Emby-Token", &admin_tok)
        .body(Body::from_stream(hanging_stream))
        .unwrap(),
    );
    // 50ms 后主动取消 Future 模拟浏览器中途关闭/断网
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), upload_fut)
            .await
            .is_err()
    );
    drop(tx);
    assert!(!paths
        .tmp_dir
        .join("updates")
        .join("QnapMediaHub_8.8.8_arm_64.qpkg.part")
        .exists());

    // 取消后立即再次上传合法包必须正常成功 (200)，不能被永久锁死为 409
    let pkg_after_cancel = build_mock_qpkg_with_meta(1024, "QnapMediaHub", "2.1.0");
    let resp = app
        .clone()
        .oneshot(
            Request::post(
                "/api/admin/updater/upload?filename=QnapMediaHub_2.1.0_arm_64.qpkg&download_only=true",
            )
            .header("X-Emby-Token", &admin_tok)
            .body(Body::from(pkg_after_cancel))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 10. 使用短期下载票据下载已校验更新包（无需 X-Emby-Token）
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/download-ticket")
                .header("X-Emby-Token", &admin_tok)
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "kind": "updater_package" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ticket_val: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    let ticket = ticket_val["ticket"].as_str().unwrap();

    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/admin/updater/download?ticket={ticket}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!body_util::collect(resp.into_body()).await.is_empty());
}

#[tokio::test]
async fn updater_downloads_through_mirror_prefix_with_sha256_verification() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let asset_name = "QnapMediaHub_9.9.9_arm_64.qpkg";
    let (qpkg_bytes, real_sha) = build_mock_qpkg(4096);
    let sha_text = format!("{real_sha}  {asset_name}\n");
    let (mock_base, mock_task) =
        start_mock_github(asset_name, qpkg_bytes.clone(), sha_text, qpkg_bytes.len() as u64).await;

    // 搭建本地加速镜像代理：接收 /{*rest} 形式的转发请求并记录命中次数
    let mirror_hits = Arc::new(AtomicUsize::new(0));
    let mirror_hits_c = mirror_hits.clone();
    let qpkg_mirror = qpkg_bytes.clone();
    let mirror_router = Router::new().route(
        "/{*rest}",
        get(move |axum::extract::Path(rest): axum::extract::Path<String>| {
            let hits = mirror_hits_c.clone();
            let bytes = qpkg_mirror.clone();
            async move {
                if rest.ends_with(".qpkg") {
                    hits.fetch_add(1, Ordering::SeqCst);
                    return (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        bytes,
                    )
                        .into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        }),
    );
    let mirror_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mirror_addr = mirror_listener.local_addr().unwrap();
    let mirror_base = format!("http://{mirror_addr}/");
    let mirror_task = tokio::spawn(async move {
        let _ = axum::serve(mirror_listener, mirror_router).await;
    });

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let mut s = db.get_settings().unwrap();
    s.update_github_proxy = mirror_base;
    db.save_settings(&s).unwrap();

    let state = AppState::new(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths.clone()),
        db,
    );
    state.updater.set_api_base_override(Some(mock_base));
    let app = build_app(state);
    let admin_tok = login_admin(&app).await;

    // 先检查更新，再执行下载校验
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/check")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/install")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(json!({ "download_only": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let mut final_phase = String::new();
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/admin/updater/status")
                    .header("X-Emby-Token", &admin_tok)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let st: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
        final_phase = st["phase"].as_str().unwrap_or("").to_string();
        if final_phase == "ready" || final_phase == "failed" {
            break;
        }
    }
    assert_eq!(final_phase, "ready");
    assert_eq!(
        mirror_hits.load(Ordering::SeqCst),
        1,
        "更新包下载应经由下载加速镜像前缀转发"
    );

    mock_task.abort();
    mirror_task.abort();
}

#[tokio::test]
async fn updater_rejects_install_when_already_on_latest_version() {
    let cur = qnap_media_hub::core::updater::current_version();
    let asset_name = format!("QnapMediaHub_{cur}_arm_64.qpkg");
    let (qpkg_bytes, real_sha) = build_mock_qpkg(4096);
    let sha_text = format!("{real_sha}  {asset_name}\n");
    let (mock_base, mock_task) =
        start_mock_github(&asset_name, qpkg_bytes.clone(), sha_text, qpkg_bytes.len() as u64).await;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths::from_data_dir(tmp.path().join("data"));
    let cfg = paths.load_or_create_config().unwrap();
    let db = Database::open(&paths.db_path).unwrap();
    db.create_user("admin", "test_admin_pw", true).unwrap();
    let state = AppState::new(
        Arc::new(AppConfig { port: 8620, ..cfg }),
        Arc::new(paths.clone()),
        db,
    );
    state.updater.set_api_base_override(Some(mock_base));
    let app = build_app(state);
    let admin_tok = login_admin(&app).await;

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/check")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let st: Value = serde_json::from_slice(&body_util::collect(resp.into_body()).await).unwrap();
    assert_eq!(st["update_available"], false);

    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/admin/updater/install")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Emby-Token", &admin_tok)
                .body(Body::from(json!({ "download_only": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body_txt = String::from_utf8_lossy(&body_util::collect(resp.into_body()).await).to_string();
    assert!(body_txt.contains("无需升级"), "expected no-upgrade rejection, got: {body_txt}");

    mock_task.abort();
}
