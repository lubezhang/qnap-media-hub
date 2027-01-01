use std::collections::HashMap;
use std::fs;
use std::path::Path;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{json_error, require_user, AppState, SERVER_VERSION};
use crate::auth::pairing::PairingVerifyError;
use crate::auth::{self, acl};
use crate::core::events::ServerEvent;
use crate::core::plex_agent::PlexAgentClient;
use crate::core::public_meta::PublicMetadataClient;
use crate::core::scanner;
use crate::core::tmdb::TmdbClient;
use crate::db::{AppSettings, InitialAdminCreateResult, ItemQuery, MediaItemRecord, UserRecord};

fn user_summary(u: &UserRecord, lib_ids: Vec<String>) -> Value {
    json!({
        "id": u.id,
        "username": u.username,
        "is_admin": u.is_admin,
        "created_at": u.created_at,
        "library_ids": lib_ids
    })
}

fn enrich_items_batch(state: &AppState, user_id: &str, items: &[MediaItemRecord]) -> Vec<Value> {
    crate::api::admin_media::enrich_items_full_batch(state, user_id, items)
}

pub async fn bootstrap_status(State(state): State<AppState>) -> Response {
    let needs_setup = state.pairing.needs_setup(&state.db);
    Json(json!({
        "needs_setup": needs_setup,
        "server_name": state.effective_server_name(),
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct BootstrapSetupReq {
    pub pairing_code: String,
    pub username: String,
    pub password: String,
}

pub async fn bootstrap_setup(
    State(state): State<AppState>,
    Json(req): Json<BootstrapSetupReq>,
) -> Response {
    if !state.pairing.needs_setup(&state.db) {
        return json_error(StatusCode::CONFLICT, "管理员账号已完成初始化，请直接登录");
    }
    if req.pairing_code.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "请输入首次启动生成的初始化配对码");
    }

    match state.pairing.verify_code(&req.pairing_code) {
        Ok(()) => {}
        Err(PairingVerifyError::AlreadyCompleted) => {
            return json_error(StatusCode::CONFLICT, "管理员账号已完成初始化，请直接登录");
        }
        Err(PairingVerifyError::RateLimited) => {
            return json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "配对码连续失败次数过多，请 10 分钟后重试，或重启 QnapMediaHub 服务刷新配对码",
            );
        }
        Err(PairingVerifyError::InvalidCode { remaining_attempts }) => {
            let msg = if remaining_attempts == 0 {
                "配对码错误，尝试次数已达上限，请 10 分钟后重试或重启服务刷新配对码".to_string()
            } else {
                format!("配对码错误，请核对后重试（当前剩余 {remaining_attempts} 次尝试机会）")
            };
            return json_error(StatusCode::UNAUTHORIZED, &msg);
        }
    }

    let uname = req.username.trim().to_string();
    if uname.is_empty()
        || uname.chars().count() > 64
        || uname.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "管理员账号名需为 1–64 个字符且不能包含空格或控制字符",
        );
    }
    if req.password.len() < 6 || req.password.chars().count() < 6 {
        return json_error(StatusCode::BAD_REQUEST, "管理员密码至少需要 6 位");
    }

    let db_c = state.db.clone();
    let uname_c = uname.clone();
    let pw_c = req.password.clone();
    let create_res =
        tokio::task::spawn_blocking(move || db_c.create_initial_admin(&uname_c, &pw_c)).await;

    let user = match create_res {
        Ok(Ok(InitialAdminCreateResult::Created(u))) => u,
        Ok(Ok(InitialAdminCreateResult::AlreadyInitialized)) => {
            state.pairing.mark_completed();
            return json_error(StatusCode::CONFLICT, "管理员账号已完成初始化，请直接登录");
        }
        Ok(Err(e)) => return json_error(StatusCode::BAD_REQUEST, &e),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("初始化管理员任务异常: {e}"),
            )
        }
    };

    state.pairing.mark_completed();
    state.login_limiter.reset(&user.username);
    tracing::info!(
        username = %user.username,
        "已通过配对码完成初始管理员设置并销毁一次性配对码"
    );

    let token = match state.db.create_token_with_protocol(
        &user.id,
        Some("admin-web"),
        Some("Browser"),
        Some("QnapMediaHub-Web"),
        "web",
    ) {
        Ok(t) => t,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    Json(json!({
        "token": token,
        "user": { "id": user.id, "username": user.username, "is_admin": user.is_admin }
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct AdminLoginReq {
    pub username: String,
    pub password: String,
}

pub async fn login(State(state): State<AppState>, Json(req): Json<AdminLoginReq>) -> Response {
    if state.pairing.needs_setup(&state.db) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "系统尚未初始化管理员账号，请先输入配对码设置管理员密码",
                "needs_setup": true
            })),
        )
            .into_response();
    }
    let uname = req.username.trim();
    if state.login_limiter.is_blocked(uname) {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "登录失败次数过多，请 10 分钟后再试",
        );
    }
    let user = match state.db.get_user_by_username(uname) {
        Ok(Some(u)) => u,
        _ => {
            state.login_limiter.record_failure(uname);
            return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
        }
    };
    let pw_check = req.password.clone();
    let hash_check = user.password_hash.clone();
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&pw_check, &hash_check))
        .await
        .unwrap_or(false);
    if !ok {
        state.login_limiter.record_failure(uname);
        return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    }
    state.login_limiter.reset(uname);
    let token = match state.db.create_token_with_protocol(
        &user.id,
        Some("admin-web"),
        Some("Browser"),
        Some("QnapMediaHub-Web"),
        "web",
    ) {
        Ok(t) => t,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    Json(json!({
        "token": token,
        "user": { "id": user.id, "username": user.username, "is_admin": user.is_admin }
    }))
    .into_response()
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let stats = state
        .db
        .get_counts_for_libs(allowed.as_deref())
        .unwrap_or_default();
    let recent_jobs = if user.is_admin {
        state.db.list_recent_scan_jobs(8).unwrap_or_default()
    } else {
        Vec::new()
    };
    let collections_count = state
        .db
        .count_collections(allowed.as_deref())
        .unwrap_or(0);
    let playlists_count = state
        .db
        .count_playlists_for_user(&user.id, user.is_admin)
        .unwrap_or(0);
    Json(json!({
        "version": SERVER_VERSION,
        "server_name": state.config.server_name,
        "server_id": state.config.server_id,
        "port": state.config.port,
        "direct_play_only": true,
        "ffprobe_available": state.probe.has_ffprobe(),
        "user": { "id": user.id, "username": user.username, "is_admin": user.is_admin },
        "stats": stats,
        "collections_count": collections_count,
        "playlists_count": playlists_count,
        "active_sessions": if user.is_admin { state.sessions.list_active().len() } else { 0 },
        "recent_jobs": recent_jobs
    }))
    .into_response()
}

/// 海报墙首页聚合接口（按用户 ACL 过滤）。
pub async fn home(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let libraries = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let (resume_items, _) = state
        .db
        .get_resume_items_for_libs(&user.id, allowed.as_deref(), 16)
        .unwrap_or_default();
    let next_up_items = state
        .db
        .get_next_up_items_for_libs(&user.id, None, allowed.as_deref(), 16)
        .unwrap_or_default();
    let latest_items = state
        .db
        .get_latest_items_for_libs(None, allowed.as_deref(), 24)
        .unwrap_or_default();
    let collections = state
        .db
        .list_collections(None, allowed.as_deref())
        .unwrap_or_default();
    let playlists = state
        .db
        .list_playlists_for_user(&user.id, user.is_admin)
        .unwrap_or_default();

    Json(json!({
        "libraries": libraries,
        "continue_watching": enrich_items_batch(&state, &user.id, &resume_items),
        "next_up": enrich_items_batch(&state, &user.id, &next_up_items),
        "latest": enrich_items_batch(&state, &user.id, &latest_items),
        "collections": collections,
        "playlists": playlists
    }))
    .into_response()
}

// ---------- Libraries ----------

pub async fn list_libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    match acl::visible_libraries(&state.db, &user) {
        Ok(libs) => Json(libs).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct CreateLibraryReq {
    pub name: String,
    pub collection_type: String,
    pub paths: Vec<String>,
    #[serde(default = "default_true")]
    pub prefer_nfo: bool,
    #[serde(default)]
    pub enable_watch: bool,
    pub language: Option<String>,
    #[serde(default = "default_true")]
    pub auto_collections: bool,
    #[serde(default)]
    pub hidden_from_home: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub agent_prefs: Option<crate::db::LibraryAgentPrefs>,
    #[serde(default)]
    pub auto_scan: bool,
}

#[derive(Deserialize)]
pub struct UpdateLibraryReq {
    pub name: String,
    pub paths: Vec<String>,
    #[serde(default = "default_true")]
    pub prefer_nfo: bool,
    #[serde(default)]
    pub enable_watch: bool,
    pub language: Option<String>,
    #[serde(default = "default_true")]
    pub auto_collections: bool,
    #[serde(default)]
    pub hidden_from_home: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub agent_prefs: Option<crate::db::LibraryAgentPrefs>,
    #[serde(default)]
    pub auto_scan: bool,
}

fn default_true() -> bool {
    true
}

fn spawn_auto_library_scan(state: &AppState, lib: &crate::db::LibraryRecord, reason: &str) {
    let guard = match scanner::try_reserve_library_scan(&state.paths, &lib.id) {
        Ok(g) => g,
        Err(existing_id) => {
            tracing::info!(
                library_id = %lib.id,
                existing_job_id = ?existing_id,
                reason,
                "该媒体库已有扫描任务运行中，转入监听防抖队列等待补扫"
            );
            state.watcher.enqueue_library(&lib.id);
            return;
        }
    };
    let job_id = match state.db.create_scan_job(Some(&lib.id)) {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(library_id = %lib.id, error = %e, reason, "创建自动扫描刮削任务失败");
            return;
        }
    };
    guard.set_job_id(job_id);
    state.events.publish(ServerEvent::ScanProgress {
        job_id: Some(job_id),
        library_id: Some(lib.id.clone()),
        library_name: Some(lib.name.clone()),
        status: "running".to_string(),
        stage: "discovering".to_string(),
        processed: 0,
        total: 0,
        matched: 0,
        failed: 0,
        current_item: None,
        detail: Some(format!("准备扫描并刮削「{}」…", lib.name)),
    });
    let db = state.db.clone();
    let paths = state.paths.clone();
    let probe = state.probe.clone();
    let events = state.events.clone();
    let lib_id = lib.id.clone();
    let reason_owned = reason.to_string();
    tokio::spawn(async move {
        if let Err(e) = scanner::run_library_scan_job_with_guard(
            &db,
            &paths,
            &lib_id,
            job_id,
            Some(&probe),
            Some(&events),
            guard,
        )
        .await
        {
            tracing::warn!(library_id = %lib_id, error = %e, reason = %reason_owned, "自动扫描刮削失败");
        }
    });
}

fn is_forbidden_media_or_browse_path(raw: &str, data_dir: &Path) -> bool {
    let is_sys = |p: &Path| -> bool {
        let s = p.to_string_lossy();
        let trimmed = s.trim_end_matches('/');
        trimmed.is_empty()
            || matches!(
                trimmed,
                "/etc"
                    | "/private/etc"
                    | "/proc"
                    | "/sys"
                    | "/dev"
                    | "/root"
                    | "/boot"
                    | "/sbin"
                    | "/bin"
                    | "/usr/sbin"
            )
            || trimmed.starts_with("/etc/")
            || trimmed.starts_with("/private/etc/")
            || trimmed.starts_with("/proc/")
            || trimmed.starts_with("/sys/")
            || trimmed.starts_with("/dev/")
            || trimmed.starts_with("/root/")
    };
    let p = Path::new(raw.trim());
    if is_sys(p) {
        return true;
    }
    let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if is_sys(&canon) {
        return true;
    }
    let data_canon = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    canon == data_canon || canon.starts_with(&data_canon)
}

pub async fn create_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CreateLibraryReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let clean_paths: Vec<String> = req
        .paths
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if req.name.trim().is_empty() || clean_paths.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "媒体库名称和路径不能为空");
    }
    if clean_paths
        .iter()
        .any(|p| is_forbidden_media_or_browse_path(p, &state.paths.data_dir))
    {
        return json_error(StatusCode::BAD_REQUEST, "不允许将系统敏感目录或程序数据目录作为媒体库路径");
    }
    let collection_type = crate::core::dict::normalize_collection_type(&req.collection_type);
    let default_agent = crate::core::dict::default_agent_for_library_type(collection_type);
    let agent = req
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_agent);
    let norm_lang = req
        .language
        .as_deref()
        .map(crate::core::dict::normalize_scrape_language)
        .filter(|s| !s.is_empty());
    let mut agent_prefs = req.agent_prefs.unwrap_or_default();
    agent_prefs.country = crate::core::dict::normalize_country_code(&agent_prefs.country);
    agent_prefs.ratings_source = crate::core::dict::normalize_ratings_source(&agent_prefs.ratings_source);
    agent_prefs.show_ordering = crate::core::dict::normalize_show_ordering(&agent_prefs.show_ordering);
    let lib = match state.db.create_library_full(
        req.name.trim(),
        collection_type,
        &clean_paths,
        req.prefer_nfo,
        req.enable_watch,
        norm_lang.as_deref(),
        req.auto_collections,
        req.hidden_from_home,
        agent,
        &agent_prefs,
    ) {
        Ok(l) => l,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let _ = state.watcher.reload(&state.db);
    state.events.publish(ServerEvent::MediaChanged {
        library_id: Some(lib.id.clone()),
        item_id: None,
        reason: "libraries_changed".to_string(),
    });
    if req.auto_scan {
        spawn_auto_library_scan(&state, &lib, "create_library");
    }
    (StatusCode::CREATED, Json(lib)).into_response()
}

pub async fn update_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdateLibraryReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let clean_paths: Vec<String> = req
        .paths
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if req.name.trim().is_empty() || clean_paths.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "媒体库名称和路径不能为空");
    }
    if clean_paths
        .iter()
        .any(|p| is_forbidden_media_or_browse_path(p, &state.paths.data_dir))
    {
        return json_error(StatusCode::BAD_REQUEST, "不允许将系统敏感目录或程序数据目录作为媒体库路径");
    }
    let existing = match state.db.get_library(&id) {
        Ok(Some(l)) => l,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "媒体库不存在"),
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let agent = req
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.agent);
    let norm_lang = req
        .language
        .as_deref()
        .map(crate::core::dict::normalize_scrape_language)
        .filter(|s| !s.is_empty());
    let needs_rescan = req.auto_scan
        && (existing.paths != clean_paths
            || existing.agent != agent
            || existing.language.as_deref() != norm_lang.as_deref());
    let mut agent_prefs = req.agent_prefs.unwrap_or(existing.agent_prefs);
    agent_prefs.country = crate::core::dict::normalize_country_code(&agent_prefs.country);
    agent_prefs.ratings_source = crate::core::dict::normalize_ratings_source(&agent_prefs.ratings_source);
    agent_prefs.show_ordering = crate::core::dict::normalize_show_ordering(&agent_prefs.show_ordering);
    match state.db.update_library_full(
        &id,
        req.name.trim(),
        &clean_paths,
        req.prefer_nfo,
        req.enable_watch,
        norm_lang.as_deref(),
        req.auto_collections,
        req.hidden_from_home,
        agent,
        &agent_prefs,
    ) {
        Ok(Some(lib)) => {
            let _ = state.watcher.reload(&state.db);
            state.events.publish(ServerEvent::MediaChanged {
                library_id: Some(lib.id.clone()),
                item_id: None,
                reason: "libraries_changed".to_string(),
            });
            if needs_rescan {
                spawn_auto_library_scan(&state, &lib, "update_library");
            }
            Json(lib).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "媒体库不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.delete_library(&id) {
        Ok(()) => {
            let _ = state.watcher.reload(&state.db);
            state.events.publish(ServerEvent::MediaChanged {
                library_id: Some(id),
                item_id: None,
                reason: "libraries_changed".to_string(),
            });
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn scan_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match scanner::scan_all_libraries_with_probe(
        &state.db,
        &state.paths,
        Some(&state.probe),
        Some(&state.events),
    )
    .await
    {
        Ok(job) => Json(job).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn scan_one(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match scanner::scan_library_with_probe(
        &state.db,
        &state.paths,
        &id,
        Some(&state.probe),
        Some(&state.events),
    )
    .await
    {
        Ok(job) => Json(job).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize, Default)]
pub struct ScanPathRequest {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

pub async fn scan_library_path(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(lib) = state.db.get_library(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体库不存在");
    };
    let mut raw_paths: Vec<String> = Vec::new();
    if let Some(p) = query.get("path") {
        if !p.trim().is_empty() {
            raw_paths.push(p.trim().to_string());
        }
    }
    if !body.is_empty() {
        match serde_json::from_slice::<ScanPathRequest>(&body) {
            Ok(req) => {
                if let Some(p) = req.path {
                    if !p.trim().is_empty() {
                        raw_paths.push(p);
                    }
                }
                if let Some(ps) = req.paths {
                    raw_paths.extend(ps);
                }
            }
            Err(e) => {
                return json_error(StatusCode::BAD_REQUEST, &format!("请求 JSON 无效: {e}"));
            }
        }
    }
    let target_dirs = match scanner::resolve_library_scan_paths(&lib, &raw_paths) {
        Ok(dirs) => dirs,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };
    match scanner::scan_library_dirs_with_probe(
        &state.db,
        &state.paths,
        &id,
        &target_dirs,
        Some(&state.probe),
        Some(&state.events),
    )
    .await
    {
        Ok(job) => Json(job).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- Media ----------

pub async fn list_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let types = query
        .get("types")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["Movie".to_string(), "Series".to_string()]);
    let q = ItemQuery {
        library_id: query.get("library_id").filter(|s| !s.trim().is_empty()).cloned(),
        allowed_library_ids: acl::visible_library_ids(&state.db, &user).unwrap_or(None),
        item_types: types,
        search_term: query.get("q").filter(|s| !s.trim().is_empty()).cloned(),
        person: query.get("person").filter(|s| !s.trim().is_empty()).cloned(),
        genre: query.get("genre").filter(|s| !s.trim().is_empty()).cloned(),
        sort_by: query.get("sort_by").cloned(),
        sort_desc: query
            .get("sort_order")
            .map(|s| s.eq_ignore_ascii_case("desc"))
            .unwrap_or(false),
        limit: query
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(200),
        start_index: query
            .get("offset")
            .or_else(|| query.get("start_index"))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0),
        only_played: query.get("played").map(|s| s == "true" || s == "1").unwrap_or(false),
        only_unplayed: query.get("unplayed").map(|s| s == "true" || s == "1").unwrap_or(false),
        only_favorite: query.get("favorite").map(|s| s == "true" || s == "1").unwrap_or(false),
        ..Default::default()
    };
    match state.db.query_items(&user.id, &q) {
        Ok((items, total)) => {
            let enriched: Vec<Value> = enrich_items_batch(&state, &user.id, &items);
            Json(json!({ "items": enriched, "total": total })).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn probe_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match scanner::probe_item(&state.db, &state.probe, &id).await {
        Ok(n) => Json(json!({ "probed_files": n })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
pub struct RematchReq {
    pub tmdb_id: String,
}

pub async fn rematch_media(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<RematchReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let job_id = format!("rematch-{id}");
    state.events.publish(ServerEvent::JobUpdate {
        job_id: job_id.clone(),
        job_type: "rematch".to_string(),
        library_id: None,
        status: "running".to_string(),
        processed: 0,
        total: 1,
        detail: Some("正在匹配并拉取元数据".to_string()),
    });
    match scanner::rematch_item_by_tmdb(&state.db, &state.paths, &id, req.tmdb_id.trim(), true).await {
        Ok(item) => {
            state.events.publish(ServerEvent::JobUpdate {
                job_id,
                job_type: "rematch".to_string(),
                library_id: Some(item.library_id.clone()),
                status: "completed".to_string(),
                processed: 1,
                total: 1,
                detail: Some(item.title.clone()),
            });
            state.events.publish(ServerEvent::LibraryUpdated {
                library_id: Some(item.library_id.clone()),
            });
            if let Ok(settings) = state.db.get_settings() {
                if settings.write_nfo_on_save {
                    let db_c = state.db.clone();
                    let paths_c = state.paths.clone();
                    let item_id_c = item.id.clone();
                    let inc_art = settings.write_artwork_on_export;
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = crate::core::nfo_writer::export_item_nfo(
                            &db_c, &paths_c, &item_id_c, inc_art, true, true,
                        ) {
                            tracing::warn!(item_id = %item_id_c, error = %e, "重新匹配后自动回写 NFO 失败");
                        }
                    });
                }
            }
            Json(item).into_response()
        }
        Err(e) => {
            state.events.publish(ServerEvent::JobUpdate {
                job_id,
                job_type: "rematch".to_string(),
                library_id: None,
                status: "failed".to_string(),
                processed: 0,
                total: 1,
                detail: Some(e.clone()),
            });
            json_error(StatusCode::BAD_REQUEST, &e)
        }
    }
}

/// TMDB 候选搜索接口（供 Web「Fix Match」按片名+年份手动点选匹配，按 Plex Levenshtein 规则打分排序）。
pub async fn search_tmdb(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let Some(term) = query.get("q").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "请输入搜索片名");
    };
    let year = query
        .get("year")
        .and_then(|s| s.trim().parse::<i32>().ok());
    let media_type = query
        .get("type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "movie".to_string());

    let settings = match state.db.get_settings() {
        Ok(s) => s,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let is_tv = media_type == "tv" || media_type == "series";
    let agent_mode = query
        .get("agent")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "auto".to_string());
    let lib_opt = query
        .get("library_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|lid| state.db.get_library(lid).ok().flatten());
    let machine_id = state.db.get_or_create_machine_id();

    let plex_client = PlexAgentClient::from_settings(&settings, lib_opt.as_ref(), None, &machine_id);
    let tmdb_client = TmdbClient::from_settings(&settings);

    let res = match agent_mode.as_str() {
        "plex" | "tv.plex.agents.movie" | "tv.plex.agents.series" => {
            let Some(pc) = plex_client else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "请先在「元数据代理」设置中填写 Plex 访问令牌 (X-Plex-Token) 或自定义提供端地址",
                );
            };
            if is_tv {
                pc.search_tv(term, year, None, None, true).await
            } else {
                pc.search_movies(term, year, None, None, None, true).await
            }
        }
        "tmdb" => {
            let Some(tc) = tmdb_client else {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "请先配置 TMDB API Key 或元数据代签代理地址",
                );
            };
            if is_tv {
                tc.search_tv_scored(term, year).await
            } else {
                tc.search_movies_scored(term, year).await
            }
        }
        "public" => {
            let pub_client = PublicMetadataClient::from_settings(&settings);
            if is_tv {
                pub_client.search_tv_scored(term, year).await
            } else {
                pub_client.search_movies_scored(term, year).await
            }
        }
        _ => {
            // 智能级联：Plex 默认刮削服务（已配置时） → 自建代理/TMDB → 公开免 Key 聚合源
            let mut plex_attempt: Option<Result<Vec<_>, String>> = None;
            if let Some(ref pc) = plex_client {
                let r = if is_tv {
                    pc.search_tv(term, year, None, None, true).await
                } else {
                    pc.search_movies(term, year, None, None, None, true).await
                };
                if let Ok(ref list) = r {
                    if !list.is_empty() {
                        plex_attempt = Some(r);
                    }
                }
            }
            if let Some(r) = plex_attempt {
                r
            } else if let Some(client) = tmdb_client {
                if is_tv {
                    client.search_tv_scored(term, year).await
                } else {
                    client.search_movies_scored(term, year).await
                }
            } else {
                let pub_client = PublicMetadataClient::from_settings(&settings);
                if is_tv {
                    pub_client.search_tv_scored(term, year).await
                } else {
                    pub_client.search_movies_scored(term, year).await
                }
            }
        }
    };
    match res {
        Ok(mut list) => {
            list.truncate(10);
            Json(list).into_response()
        }
        Err(e) => json_error(StatusCode::BAD_GATEWAY, &e),
    }
}

// ---------- Users & ACL ----------

pub async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let users = state.db.list_users().unwrap_or_default();
    let out: Vec<Value> = users
        .iter()
        .map(|u| {
            let perms = state
                .db
                .get_user_library_permissions(&u.id)
                .unwrap_or_default();
            user_summary(u, perms)
        })
        .collect();
    Json(out).into_response()
}

#[derive(Deserialize)]
pub struct CreateUserReq {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub library_ids: Vec<String>,
}

pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CreateUserReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    let uname = req.username.trim();
    if uname.is_empty()
        || uname.chars().count() > 64
        || uname.chars().any(|c| c.is_control())
        || req.password.chars().count() < 6
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "用户名须为 1-64 个合法字符且密码至少 6 个字符",
        );
    }
    let created = match state
        .db
        .create_user(uname, &req.password, req.is_admin)
    {
        Ok(u) => u,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, &e),
    };
    if !req.is_admin {
        let _ = state
            .db
            .set_user_library_permissions(&created.id, &req.library_ids);
    }
    (
        StatusCode::CREATED,
        Json(user_summary(&created, req.library_ids)),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct UpdateUserReq {
    pub is_admin: Option<bool>,
    pub password: Option<String>,
}

pub async fn update_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<UpdateUserReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    let mut should_revoke_all = false;
    if let Some(is_admin) = req.is_admin {
        match state.db.update_user_role(&id, is_admin) {
            Ok(was_admin) => {
                if was_admin && !is_admin {
                    should_revoke_all = true;
                }
            }
            Err(e) if e.contains("最后一位管理员") => {
                return json_error(StatusCode::BAD_REQUEST, &e);
            }
            Err(e) if e.contains("不存在") => {
                return json_error(StatusCode::NOT_FOUND, &e);
            }
            Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }
    if let Some(pw) = req.password.filter(|s| !s.is_empty()) {
        if pw.chars().count() < 6 {
            return json_error(StatusCode::BAD_REQUEST, "密码至少 6 个字符");
        }
        if let Err(e) = state.db.update_user_password(&id, &pw) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
        should_revoke_all = true;
    }
    if should_revoke_all {
        let _ = state.db.revoke_user_tokens_except(&id, None);
    }
    match state.db.get_user_by_id(&id) {
        Ok(Some(u)) => {
            let perms = state
                .db
                .get_user_library_permissions(&u.id)
                .unwrap_or_default();
            Json(user_summary(&u, perms)).into_response()
        }
        _ => json_error(StatusCode::NOT_FOUND, "用户不存在"),
    }
}

pub async fn delete_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    if admin.id == id {
        return json_error(StatusCode::BAD_REQUEST, "不能删除当前登录管理员");
    }
    match state.db.delete_user(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct SetPermsReq {
    pub library_ids: Vec<String>,
}

pub async fn get_user_permissions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    match state.db.get_user_library_permissions(&id) {
        Ok(ids) => Json(json!({ "user_id": id, "library_ids": ids })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn set_user_permissions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<SetPermsReq>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&admin) {
        return r;
    }
    match state.db.set_user_library_permissions(&id, &req.library_ids) {
        Ok(()) => Json(json!({ "user_id": id, "library_ids": req.library_ids })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn create_user_plex_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !admin.is_admin && admin.id != id {
        return json_error(StatusCode::FORBIDDEN, "无权为他人生成 Token");
    }
    match state.db.create_token_with_protocol(
        &id,
        Some("plex-manual"),
        Some("Web Generated"),
        Some("Plex"),
        "plex",
    ) {
        Ok(token) => Json(json!({ "token": token })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Collections ----------

pub async fn list_collections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let lib_filter = query.get("library_id").filter(|s| !s.trim().is_empty()).map(|s| s.as_str());
    match state.db.list_collections(lib_filter, allowed.as_deref()) {
        Ok(cols) => Json(cols).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct CollectionReq {
    pub name: String,
    pub overview: Option<String>,
    pub library_id: Option<String>,
}

pub async fn create_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CollectionReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    if req.name.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "合集名称不能为空");
    }
    match state
        .db
        .create_collection(req.library_id.as_deref(), req.name.trim(), req.overview.as_deref())
    {
        Ok(col) => (StatusCode::CREATED, Json(col)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_collection_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(col) = state.db.get_collection(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "合集不存在");
    };
    if let Some(lib_id) = col.library_id.as_deref() {
        if !acl::can_access_library(&state.db, &user, lib_id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该合集");
        }
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let items = state
        .db
        .list_collection_items(&id, allowed.as_deref())
        .unwrap_or_default();
    Json(json!({
        "collection": col,
        "items": enrich_items_batch(&state, &user.id, &items)
    }))
    .into_response()
}

pub async fn update_collection(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<CollectionReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state
        .db
        .update_collection(&id, req.name.trim(), req.overview.as_deref())
    {
        Ok(Some(col)) => Json(col).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "合集不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_collection(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let _ = state.db.delete_collection(&id);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
pub struct ItemIdReq {
    pub item_id: String,
}

pub async fn add_collection_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ItemIdReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.add_item_to_collection(&id, &req.item_id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn remove_collection_item(
    State(state): State<AppState>,
    AxumPath((id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let _ = state.db.remove_item_from_collection(&id, &item_id);
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Playlists ----------

pub async fn list_playlists(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    match state.db.list_playlists_for_user(&user.id, user.is_admin) {
        Ok(pls) => Json(pls).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct PlaylistReq {
    pub name: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub is_public: bool,
}

pub async fn create_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<PlaylistReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if req.name.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "播放列表名称不能为空");
    }
    match state.db.create_playlist(
        &user.id,
        req.name.trim(),
        req.summary.as_deref(),
        "video",
        req.is_public,
    ) {
        Ok(pl) => (StatusCode::CREATED, Json(pl)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_playlist_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_access_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该播放列表");
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let entries = state
        .db
        .list_playlist_items(&id, allowed.as_deref())
        .unwrap_or_default();
    let entry_items: Vec<MediaItemRecord> = entries.iter().map(|e| e.item.clone()).collect();
    let entry_values = enrich_items_batch(&state, &user.id, &entry_items);
    Json(json!({
        "playlist": pl,
        "items": entries.iter().zip(entry_values.into_iter()).map(|(e, val)| {
            json!({
                "position": e.position,
                "item": val
            })
        }).collect::<Vec<_>>()
    }))
    .into_response()
}

pub async fn update_playlist(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<PlaylistReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    match state
        .db
        .update_playlist(&id, req.name.trim(), req.summary.as_deref(), req.is_public)
    {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "播放列表不存在"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn delete_playlist(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权删除该播放列表");
    }
    let _ = state.db.delete_playlist(&id);
    StatusCode::NO_CONTENT.into_response()
}

pub async fn add_playlist_item(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ItemIdReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    if !acl::can_access_item(&state.db, &user, &req.item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权添加该媒体条目");
    }
    match state.db.add_playlist_items(&id, &[req.item_id]) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

pub async fn remove_playlist_item(
    State(state): State<AppState>,
    AxumPath((id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    let _ = state.db.remove_playlist_item(&id, &item_id);
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Stats & Tasks ----------

pub async fn get_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let summary_7d = state.db.get_playback_stats(7).unwrap_or_default();
    let summary_30d = state.db.get_playback_stats(30).unwrap_or_default();
    let history = state.db.list_playback_history(30).unwrap_or_default();
    let active_sessions = state.sessions.list_active();
    Json(json!({
        "summary_7d": summary_7d,
        "summary_30d": summary_30d,
        "active_sessions": active_sessions,
        "history": history
    }))
    .into_response()
}

pub async fn list_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    Json(state.scheduler.list_tasks()).into_response()
}

pub async fn run_task(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state
        .scheduler
        .run_task(
            &name,
            &state.db,
            &state.paths,
            &state.probe,
            &state.events,
            &state.sessions,
            &state.updater,
        )
        .await
    {
        Ok(message) => Json(json!({ "name": name, "result": message })).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, &e),
    }
}

// ---------- Settings & FS ----------

pub async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    match state.db.get_settings() {
        Ok(s) => Json(s).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(mut s): Json<AppSettings>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    for (label, raw) in [
        ("外网访问地址", s.public_url.as_str()),
        ("TMDB API 地址", s.tmdb_api_base.as_str()),
        ("TMDB 图片地址", s.tmdb_image_base.as_str()),
        ("Plex 元数据地址", s.plex_metadata_url.as_str()),
    ] {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if let Err(e) = crate::core::net_guard::validate_outbound_url(trimmed, true) {
                return json_error(StatusCode::BAD_REQUEST, &format!("{label} 无效: {e}"));
            }
        }
    }
    if !s.http_proxy.trim().is_empty() {
        if let Err(e) = reqwest::Proxy::all(s.http_proxy.trim()) {
            return json_error(StatusCode::BAD_REQUEST, &format!("HTTP 代理地址无效: {e}"));
        }
    }
    let norm_lang = crate::core::dict::normalize_scrape_language(&s.language);
    s.language = if norm_lang.is_empty() {
        crate::core::dict::DEFAULT_SCRAPE_LANGUAGE.to_string()
    } else {
        norm_lang
    };
    let norm_country = crate::core::dict::normalize_country_code(&s.plex_metadata_country);
    s.plex_metadata_country = if norm_country.is_empty() {
        crate::core::dict::DEFAULT_COUNTRY.to_string()
    } else {
        norm_country
    };
    let norm_ratings = crate::core::dict::normalize_ratings_source(&s.plex_ratings_source);
    s.plex_ratings_source = if norm_ratings.is_empty() {
        crate::core::dict::DEFAULT_RATINGS_SOURCE.to_string()
    } else {
        norm_ratings
    };
    let norm_ordering = crate::core::dict::normalize_show_ordering(&s.plex_show_ordering);
    s.plex_show_ordering = if norm_ordering.is_empty() {
        crate::core::dict::DEFAULT_SHOW_ORDERING.to_string()
    } else {
        norm_ordering
    };
    let norm_aud = crate::core::dict::normalize_media_language(&s.default_audio_language);
    s.default_audio_language = if norm_aud.is_empty() {
        crate::core::dict::DEFAULT_MEDIA_LANGUAGE.to_string()
    } else {
        norm_aud
    };
    let norm_sub = crate::core::dict::normalize_media_language(&s.default_subtitle_language);
    s.default_subtitle_language = if norm_sub.is_empty() {
        crate::core::dict::DEFAULT_MEDIA_LANGUAGE.to_string()
    } else {
        norm_sub
    };
    s.default_subtitle_mode = s.default_subtitle_mode.min(2);
    s.update_channel = crate::core::updater::normalize_channel(&s.update_channel).to_string();
    s.update_github_repo = crate::core::updater::DEFAULT_GITHUB_REPO.to_string();
    let upd_proxy = s.update_github_proxy.trim().to_string();
    if !upd_proxy.is_empty() {
        if let Err(e) = crate::core::net_guard::validate_outbound_url(&upd_proxy, true) {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("下载加速镜像前缀无效: {e}"),
            );
        }
    }
    s.update_github_proxy = upd_proxy;
    s.update_check_interval_hours = s.update_check_interval_hours.clamp(1, 168);
    match state.db.save_settings(&s) {
        Ok(()) => {
            state.logs.set_max_files(s.log_max_files);
            crate::core::log_capture::apply_dynamic_log_level(s.log_debug, s.log_verbose);
            let _ = state.watcher.reload(&state.db);
            Json(s).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
pub struct ChangePasswordReq {
    pub old_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<ChangePasswordReq>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let rate_key = format!("pw:{}", user.id);
    if state.login_limiter.is_blocked(&rate_key) {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "密码尝试次数过多，请 10 分钟后再试",
        );
    }
    let old_pw = req.old_password.clone();
    let stored_hash = user.password_hash.clone();
    let verified = tokio::task::spawn_blocking(move || auth::verify_password(&old_pw, &stored_hash))
        .await
        .unwrap_or(false);
    if !verified {
        state.login_limiter.record_failure(&rate_key);
        return json_error(StatusCode::BAD_REQUEST, "当前密码不正确");
    }
    state.login_limiter.reset(&rate_key);
    if req.new_password.chars().count() < 6 {
        return json_error(StatusCode::BAD_REQUEST, "新密码至少 6 个字符");
    }
    let current_raw_token = auth::extract_client_auth(&headers, &query).token;
    match state.db.update_user_password(&user.id, &req.new_password) {
        Ok(()) => {
            let _ = state
                .db
                .revoke_user_tokens_except(&user.id, current_raw_token.as_deref());
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn browse_fs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if let Err(r) = acl::require_admin(&user) {
        return r;
    }
    let requested = query.get("path").map(|s| s.trim()).filter(|s| !s.is_empty());
    let default_root = if Path::new("/share").is_dir() {
        "/share"
    } else {
        "/"
    };
    let current_path = Path::new(requested.unwrap_or(default_root));
    if !current_path.is_dir() {
        return json_error(StatusCode::BAD_REQUEST, "目录不存在或无权限访问");
    }
    if requested.is_some()
        && is_forbidden_media_or_browse_path(
            &current_path.to_string_lossy(),
            &state.paths.data_dir,
        )
    {
        return json_error(StatusCode::FORBIDDEN, "禁止浏览系统敏感目录或程序数据目录");
    }

    let current_path_buf = current_path.to_path_buf();
    let dirs = tokio::task::spawn_blocking(move || {
        let mut list = Vec::new();
        if let Ok(entries) = fs::read_dir(&current_path_buf) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !name.starts_with('.') {
                        list.push(json!({
                            "name": name,
                            "path": p.to_string_lossy().to_string()
                        }));
                    }
                }
            }
        }
        list.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });
        list
    })
    .await
    .unwrap_or_default();
    let parent = current_path
        .parent()
        .map(|p| p.to_string_lossy().to_string());
    Json(json!({
        "current": current_path.to_string_lossy().to_string(),
        "parent": parent,
        "directories": dirs
    }))
    .into_response()
}
