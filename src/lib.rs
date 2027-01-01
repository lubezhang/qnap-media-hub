pub mod api;
pub mod auth;
pub mod config;
pub mod core;
pub mod db;
pub mod web;

use std::collections::HashMap;

use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, head, post, put};
use axum::Router;
use std::time::Instant;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

use crate::api::{admin, admin_ext, admin_media, healthz, jellyfin, plex, stream, AppState};

fn sanitize_query(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query.filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let kl = k.to_ascii_lowercase();
            if matches!(
                kl.as_str(),
                "api_key"
                    | "apikey"
                    | "token"
                    | "x-plex-token"
                    | "x-emby-token"
                    | "pw"
                    | "password"
                    | "pairing_code"
            ) {
                parts.push(format!("{k}=***"));
            } else {
                parts.push(format!("{k}={v}"));
            }
        } else {
            parts.push(pair.to_string());
        }
    }
    format!("?{}", parts.join("&"))
}

async fn access_log_middleware(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if path.starts_with("/assets/") || path == "/api/admin/status" || path == "/healthz" {
        return next.run(req).await;
    }
    let method = req.method().clone();
    let query_safe = sanitize_query(req.uri().query());
    let started = Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let ms = started.elapsed().as_millis();
    // 对高频图片/探活/206 分片请求在正常态降级 DEBUG，避免刷屏与唤醒 QNAP 机械盘
    let is_noisy = status == 206
        || path.contains("/Images/")
        || path.contains("/photo/:/transcode")
        || path.ends_with("/System/Ping")
        || path.ends_with("/thumb")
        || path.ends_with("/art");
    if status >= 400 {
        tracing::warn!(
            method = %method,
            uri = %format!("{path}{query_safe}"),
            status,
            ms,
            "HTTP 请求"
        );
    } else if is_noisy {
        tracing::debug!(
            method = %method,
            uri = %format!("{path}{query_safe}"),
            status,
            ms,
            "HTTP 请求"
        );
    } else {
        tracing::info!(
            method = %method,
            uri = %format!("{path}{query_safe}"),
            status,
            ms,
            "HTTP 请求"
        );
    }
    resp
}

async fn root_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_plex_req = headers.contains_key("x-plex-token")
        || headers.contains_key("x-plex-client-identifier")
        || query.contains_key("X-Plex-Token")
        || query.contains_key("X-Plex-Format")
        || (accept.contains("xml") && !accept.contains("text/html"));
    if is_plex_req {
        plex::routes::server_root(State(state), headers, Query(query)).await
    } else {
        web::index_html().await
    }
}

fn jellyfin_router() -> Router<AppState> {
    Router::new()
        // 系统发现与插件
        .route("/System/Info/Public", get(jellyfin::system_info_public))
        .route("/System/Info", get(jellyfin::system_info))
        .route("/System/Endpoint", get(jellyfin::get_system_endpoint))
        .route("/System/Ping", get(jellyfin::system_ping).post(jellyfin::system_ping))
        .route("/Plugins", get(jellyfin::get_plugins))
        // 用户与认证
        .route("/Users/AuthenticateByName", post(jellyfin::authenticate_by_name))
        .route("/Users/Public", get(jellyfin::users_public))
        .route("/Users/Me", get(jellyfin::get_user_me))
        .route("/Users/{user_id}", get(jellyfin::get_user_by_id))
        .route("/Users/{user_id}/Views", get(jellyfin::get_user_views))
        .route("/Users/{user_id}/GroupingOptions", get(jellyfin::get_grouping_options))
        .route("/UserViews", get(jellyfin::get_user_views))
        .route("/UserViews/GroupingOptions", get(jellyfin::get_grouping_options))
        // 媒体库与筛选
        .route("/Library/MediaFolders", get(jellyfin::get_user_views))
        .route("/Library/VirtualFolders", get(jellyfin::get_virtual_folders))
        .route("/DisplayPreferences/{id}", get(jellyfin::get_display_preferences))
        .route("/Items/Counts", get(jellyfin::get_item_counts))
        .route("/Users/{user_id}/Items/Counts", get(jellyfin::get_item_counts))
        .route("/Items/Filters", get(jellyfin::get_items_filters))
        .route("/Items/Filters2", get(jellyfin::get_items_filters))
        .route("/Users/{user_id}/Items/Filters", get(jellyfin::get_items_filters))
        .route("/Items/Root", get(jellyfin::get_root_folder))
        .route("/Users/{user_id}/Items/Root", get(jellyfin::get_root_folder))
        .route("/Genres", get(jellyfin::get_genres))
        .route("/Persons", get(jellyfin::get_persons))
        .route("/Persons/{name}", get(jellyfin::get_person_by_name))
        .route("/Studios", get(jellyfin::get_studios))
        // 条目查询
        .route("/Items", get(jellyfin::get_items))
        .route("/Items/Latest", get(jellyfin::get_latest_items))
        .route("/UserItems/Resume", get(jellyfin::get_resume_items))
        .route("/Items/{item_id}", get(jellyfin::get_item_detail_by_id))
        .route("/Items/{item_id}/Similar", get(jellyfin::get_similar_items_by_id))
        .route("/Items/{item_id}/Ancestors", get(jellyfin::get_ancestors_by_id))
        .route("/Items/{item_id}/LocalTrailers", get(jellyfin::get_local_trailers_by_id))
        .route("/Items/{item_id}/SpecialFeatures", get(jellyfin::get_special_features_by_id))
        .route("/Items/{item_id}/ThemeMedia", get(jellyfin::get_theme_media))
        .route("/Users/{user_id}/Items", get(jellyfin::get_user_items))
        .route("/Users/{user_id}/Items/Latest", get(jellyfin::get_latest_items))
        .route("/Users/{user_id}/Items/Resume", get(jellyfin::get_resume_items))
        .route("/Users/{user_id}/Items/{item_id}", get(jellyfin::get_item_detail))
        .route("/Users/{user_id}/Items/{item_id}/SpecialFeatures", get(jellyfin::get_special_features))
        .route("/Users/{user_id}/Items/{item_id}/LocalTrailers", get(jellyfin::get_local_trailers))
        .route("/Users/{user_id}/Items/{item_id}/Ancestors", get(jellyfin::get_ancestors))
        .route("/Users/{user_id}/Items/{item_id}/Similar", get(jellyfin::get_similar_items))
        .route("/Users/{user_id}/Items/{item_id}/Intros", get(jellyfin::empty_query_result))
        // 播放列表
        .route("/Playlists", post(jellyfin::create_playlist))
        .route(
            "/Playlists/{playlist_id}/Items",
            get(jellyfin::get_playlist_items)
                .post(jellyfin::add_playlist_items)
                .delete(jellyfin::delete_playlist_items),
        )
        // 剧集
        .route("/Shows/{series_id}/Seasons", get(jellyfin::get_seasons))
        .route("/Shows/{series_id}/Episodes", get(jellyfin::get_episodes))
        .route("/Shows/NextUp", get(jellyfin::get_next_up))
        // 播放信息
        .route(
            "/Items/{item_id}/PlaybackInfo",
            get(jellyfin::get_playback_info).post(jellyfin::get_playback_info),
        )
        .route(
            "/Users/{user_id}/Items/{item_id}/PlaybackInfo",
            get(jellyfin::get_playback_info_for_user).post(jellyfin::get_playback_info_for_user),
        )
        // 图片资源
        .route(
            "/Items/{item_id}/Images/{image_type}",
            get(stream::get_item_image).head(stream::get_item_image),
        )
        .route(
            "/Items/{item_id}/Images/{image_type}/{index}",
            get(stream::get_item_image_indexed).head(stream::get_item_image_indexed),
        )
        .route(
            "/Images/People/{filename}",
            get(stream::get_person_image).head(stream::get_person_image),
        )
        // 视频与外挂字幕直连流
        .route(
            "/Videos/{item_id}/stream",
            get(stream::stream_video).head(stream::stream_video),
        )
        .route(
            "/Videos/{item_id}/stream.{ext}",
            get(stream::stream_video).head(stream::stream_video),
        )
        .route(
            "/Items/{item_id}/Download",
            get(stream::stream_video).head(stream::stream_video),
        )
        .route(
            "/Videos/{item_id}/{media_source_id}/Subtitles/{index}/{*tail}",
            get(stream::stream_subtitle).head(stream::stream_subtitle),
        )
        // 播放进度、会话、已看、收藏
        .route("/Sessions/Playing", post(jellyfin::sessions_playing))
        .route("/Sessions/Playing/Progress", post(jellyfin::sessions_progress))
        .route("/Sessions/Playing/Stopped", post(jellyfin::sessions_stopped))
        .route("/Sessions/Capabilities", post(jellyfin::no_content_ok))
        .route("/Sessions/Capabilities/Full", post(jellyfin::no_content_ok))
        .route("/Sessions/Logout", post(jellyfin::no_content_ok))
        .route(
            "/Users/{user_id}/PlayedItems/{item_id}",
            post(jellyfin::mark_played).delete(jellyfin::unmark_played),
        )
        .route(
            "/Users/{user_id}/FavoriteItems/{item_id}",
            post(jellyfin::mark_favorite).delete(jellyfin::unmark_favorite),
        )
}

fn plex_router() -> Router<AppState> {
    // Plex 协议使用字面量 `:` 路径段（如 `/:/timeline`、`/photo/:/transcode`），
    // 所有参数仍严格使用 axum 0.8 `{param}` 语法；此处仅允许字面量 `:` 段。
    Router::new()
        .without_v07_checks()
        .route("/api/plex/login", post(plex::plex_login))
        .route("/identity", get(plex::routes::identity))
        .route("/library/sections", get(plex::routes::library_sections))
        .route("/library/sections/{id}/all", get(plex::routes::section_all))
        .route(
            "/library/sections/{id}/refresh",
            get(plex::routes::section_refresh).post(plex::routes::section_refresh),
        )
        .route(
            "/library/sections/{id}/collections",
            get(plex::routes::section_collections),
        )
        .route(
            "/library/collections/{id}/children",
            get(plex::routes::collection_children),
        )
        .route(
            "/library/metadata/{id}",
            get(plex::routes::metadata_detail).delete(plex::routes::metadata_delete),
        )
        .route(
            "/library/metadata/{id}/refresh",
            put(plex::routes::metadata_refresh).post(plex::routes::metadata_refresh),
        )
        .route(
            "/library/metadata/{id}/analyze",
            put(plex::routes::metadata_analyze).post(plex::routes::metadata_analyze),
        )
        .route(
            "/library/metadata/{id}/unmatch",
            put(plex::routes::metadata_unmatch).post(plex::routes::metadata_unmatch),
        )
        .route(
            "/library/metadata/{id}/split",
            put(plex::routes::metadata_split).post(plex::routes::metadata_split),
        )
        .route(
            "/library/metadata/{id}/merge",
            put(plex::routes::metadata_merge).post(plex::routes::metadata_merge),
        )
        .route(
            "/library/metadata/{id}/media/{media_id}",
            delete(plex::routes::metadata_delete_media),
        )
        .route(
            "/library/metadata/{id}/related",
            get(plex::routes::metadata_related),
        )
        .route(
            "/library/metadata/{id}/subtitles",
            get(plex::routes::metadata_search_subtitles),
        )
        .route(
            "/library/metadata/{id}/similar",
            get(plex::routes::metadata_related),
        )
        .route(
            "/library/metadata/{id}/posters",
            get(plex::routes::metadata_list_posters)
                .post(plex::routes::metadata_set_poster)
                .put(plex::routes::metadata_set_poster),
        )
        .route(
            "/library/metadata/{id}/arts",
            get(plex::routes::metadata_list_arts)
                .post(plex::routes::metadata_set_art)
                .put(plex::routes::metadata_set_art),
        )
        .route(
            "/library/metadata/{id}/poster",
            put(plex::routes::metadata_select_poster)
                .delete(plex::routes::metadata_delete_poster),
        )
        .route(
            "/library/metadata/{id}/art",
            put(plex::routes::metadata_select_art).delete(plex::routes::metadata_delete_art),
        )
        .route("/library/parts/{part_id}", put(plex::routes::part_set_streams))
        .route(
            "/library/parts/{part_id}/subtitles",
            post(plex::routes::part_upload_subtitle)
                .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route("/system/agents", get(plex::routes::system_agents))
        .route(
            "/library/metadata/{id}/children",
            get(plex::routes::metadata_children),
        )
        .route(
            "/library/metadata/{id}/thumb",
            get(plex::routes::metadata_thumb).head(plex::routes::metadata_thumb),
        )
        .route(
            "/library/metadata/{id}/art",
            get(plex::routes::metadata_art).head(plex::routes::metadata_art),
        )
        .route("/library/recentlyAdded", get(plex::routes::recently_added))
        .route("/library/onDeck", get(plex::routes::on_deck))
        .route(
            "/hubs/home/continueWatching",
            get(plex::routes::continue_watching),
        )
        .route("/hubs/home/recentlyAdded", get(plex::routes::recently_added))
        .route("/hubs/home/onDeck", get(plex::routes::on_deck))
        .route("/hubs/search", get(plex::routes::hubs_search))
        .route(
            "/playlists",
            get(plex::routes::playlists_list).post(plex::routes::playlists_create),
        )
        .route(
            "/playlists/{id}",
            get(plex::routes::playlist_detail).delete(plex::routes::playlist_delete),
        )
        .route(
            "/playlists/{id}/items",
            get(plex::routes::playlist_items).put(plex::routes::playlist_add_item),
        )
        .route(
            "/playlists/{id}/items/{item_id}",
            delete(plex::routes::playlist_remove_item),
        )
        .route(
            "/library/parts/{part_id}/{any}/{filename}",
            get(plex::routes::library_part_file).head(plex::routes::library_part_file),
        )
        .route("/photo/:/transcode", get(plex::routes::photo_transcode))
        .route(
            "/video/:/transcode/universal/start.m3u8",
            get(plex::routes::video_transcode_disabled),
        )
        .route(
            "/:/timeline",
            get(plex::routes::timeline).post(plex::routes::timeline),
        )
        .route(
            "/:/scrobble",
            get(plex::routes::scrobble).post(plex::routes::scrobble),
        )
        .route(
            "/:/unscrobble",
            get(plex::routes::unscrobble).post(plex::routes::unscrobble),
        )
        .route("/status/sessions", get(plex::routes::status_sessions))
        .route(
            "/status/sessions/history/all",
            get(plex::routes::status_history),
        )
        .route(
            "/status/sessions/terminate",
            delete(plex::routes::status_session_terminate),
        )
        .route(
            "/:/prefs",
            get(plex::routes::get_prefs).put(plex::routes::set_prefs),
        )
        .route("/butler", get(plex::routes::butler_tasks))
        .route("/butler/{task}", post(plex::routes::butler_run_task))
        .route("/activities", get(plex::routes::activities))
        .route("/library/optimize", put(plex::routes::library_optimize))
        .route(
            "/library/clean/bundles",
            put(plex::routes::library_clean_bundles),
        )
        .route(
            "/library/sections/{id}/emptyTrash",
            put(plex::routes::section_empty_trash),
        )
        .route(
            "/diagnostics/logs",
            get(admin_ext::download_logs),
        )
        .route(
            "/diagnostics/databases",
            get(admin_ext::download_database),
        )
        .route(
            "/statistics/bandwidth",
            get(plex::routes::statistics_bandwidth),
        )
        .route(
            "/:/websockets/notifications",
            get(plex::routes::ws_notifications),
        )
}

pub fn build_app(state: AppState) -> Router {
    Router::new()
        .without_v07_checks()
        // 健康检查与内嵌 Web（根路径按 Plex/浏览器内容协商）
        .route("/healthz", get(healthz))
        .route("/", get(root_handler))
        .route("/web", get(web::index_html))
        .route("/web/", get(web::index_html))
        .route("/web/index.html", get(web::index_html))
        .route("/admin", get(web::index_html))
        .route("/assets/{*path}", get(web::static_asset))
        // 纯 Rust 外挂字幕转 WebVTT
        .route(
            "/api/stream/subtitles/{item_id}/{file_id}/{index}",
            get(stream::stream_subtitle_vtt),
        )
        // Admin / Web API
        .route("/api/admin/bootstrap/status", get(admin::bootstrap_status))
        .route("/api/admin/bootstrap/setup", post(admin::bootstrap_setup))
        .route("/api/admin/login", post(admin::login))
        .route("/api/admin/status", get(admin::status))
        .route("/api/admin/home", get(admin::home))
        .route(
            "/api/admin/libraries",
            get(admin::list_libraries).post(admin::create_library),
        )
        .route(
            "/api/admin/libraries/{id}",
            put(admin::update_library).delete(admin::delete_library),
        )
        .route("/api/admin/libraries/{id}/scan", post(admin::scan_one))
        .route("/api/admin/libraries/{id}/scan-path", post(admin::scan_library_path))
        .route("/api/admin/libraries/{id}/export-nfo", post(admin_ext::export_library_nfo))
        .route("/api/admin/scan", post(admin::scan_all))
        .route("/api/admin/media", get(admin::list_media))
        .route("/api/admin/media/{id}/probe", post(admin::probe_media))
        .route("/api/admin/media/{id}/rematch", post(admin::rematch_media))
        .route("/api/admin/media/{id}/export-nfo", post(admin_ext::export_media_nfo))
        .route("/api/admin/tmdb/search", get(admin::search_tmdb))
        .route("/api/admin/tmdb/tv/{tmdb_id}/episode-groups", get(admin_media::get_tmdb_episode_groups))
        .route("/api/admin/metadata/search", get(admin::search_tmdb))
        .route("/api/admin/metadata/image-proxy", get(admin_ext::proxy_metadata_image))
        .route(
            "/api/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route(
            "/api/admin/users/{id}",
            put(admin::update_user).delete(admin::delete_user),
        )
        .route(
            "/api/admin/users/{id}/permissions",
            get(admin::get_user_permissions).put(admin::set_user_permissions),
        )
        .route(
            "/api/admin/users/{id}/plex-token",
            post(admin::create_user_plex_token),
        )
        .route(
            "/api/admin/collections",
            get(admin::list_collections).post(admin::create_collection),
        )
        .route(
            "/api/admin/collections/{id}",
            get(admin::get_collection_detail)
                .put(admin::update_collection)
                .delete(admin::delete_collection),
        )
        .route(
            "/api/admin/collections/{id}/items",
            post(admin::add_collection_item),
        )
        .route(
            "/api/admin/collections/{id}/items/{item_id}",
            delete(admin::remove_collection_item),
        )
        .route(
            "/api/admin/playlists",
            get(admin::list_playlists).post(admin::create_playlist),
        )
        .route(
            "/api/admin/playlists/{id}",
            get(admin::get_playlist_detail)
                .put(admin::update_playlist)
                .delete(admin::delete_playlist),
        )
        .route(
            "/api/admin/playlists/{id}/items",
            post(admin::add_playlist_item),
        )
        .route(
            "/api/admin/playlists/{id}/items/{item_id}",
            delete(admin::remove_playlist_item),
        )
        .route("/api/admin/stats", get(admin::get_stats))
        .route("/api/admin/tasks", get(admin::list_tasks))
        .route("/api/admin/tasks/{name}/run", post(admin::run_task))
        .route("/api/admin/settings", get(admin::get_settings).put(admin::save_settings))
        .route("/api/admin/password", put(admin::change_password))
        .route("/api/admin/fs", get(admin::browse_fs))
        // 扩展管理端 API（WS / 账户 / 设备 / Webhooks / 仪表盘 / 警报 / 维护 / 诊断）
        .route("/api/admin/ws", get(admin_ext::admin_ws))
        .route("/api/admin/dictionaries", get(admin_ext::get_dictionaries))
        .route("/api/admin/account", get(admin_ext::get_account))
        .route(
            "/api/admin/account/preferences",
            put(admin_ext::update_account_preferences),
        )
        .route("/api/admin/devices", get(admin_ext::list_devices))
        .route(
            "/api/admin/devices/{token_id}",
            delete(admin_ext::revoke_device),
        )
        .route(
            "/api/admin/webhooks",
            get(admin_ext::list_webhooks).post(admin_ext::create_webhook),
        )
        .route(
            "/api/admin/webhooks/{id}",
            put(admin_ext::update_webhook).delete(admin_ext::delete_webhook),
        )
        .route("/api/admin/webhooks/{id}/test", post(admin_ext::test_webhook))
        .route("/api/admin/dashboard", get(admin_ext::get_dashboard))
        .route("/api/admin/activity", get(admin_ext::get_activity))
        .route(
            "/api/admin/sessions/{session_key}",
            delete(admin_ext::terminate_session),
        )
        .route(
            "/api/admin/alerts",
            get(admin_ext::list_alerts).delete(admin_ext::clear_alerts),
        )
        .route("/api/admin/jobs", get(admin_ext::list_jobs))
        .route("/api/admin/jobs/{job_id}/pause", post(admin_ext::pause_job))
        .route("/api/admin/jobs/{job_id}/resume", post(admin_ext::resume_job))
        .route("/api/admin/jobs/{job_id}/stop", post(admin_ext::stop_job))
        .route("/api/admin/logs", get(admin_ext::list_logs))
        .route(
            "/api/admin/libraries/{id}/refresh-metadata",
            post(admin_ext::refresh_library_metadata),
        )
        .route(
            "/api/admin/libraries/{id}/analyze",
            post(admin_ext::analyze_library),
        )
        .route(
            "/api/admin/libraries/{id}/empty-trash",
            post(admin_ext::empty_library_trash),
        )
        .route(
            "/api/admin/media/{id}",
            get(admin_media::get_media_detail)
                .put(admin_ext::edit_media)
                .delete(admin_ext::delete_media),
        )
        .route("/api/admin/media/batch", post(admin_media::batch_media))
        .route(
            "/api/admin/media/{id}/refresh",
            post(admin_media::refresh_media),
        )
        .route(
            "/api/admin/media/{id}/analyze",
            post(admin_media::analyze_media),
        )
        .route(
            "/api/admin/media/{id}/split",
            post(admin_media::split_media),
        )
        .route(
            "/api/admin/media/{id}/merge",
            post(admin_media::merge_media),
        )
        .route(
            "/api/admin/media/{id}/watched",
            post(admin_media::mark_watched_tree).delete(admin_media::unmark_watched_tree),
        )
        .route(
            "/api/admin/media/{id}/reset-progress",
            post(admin_media::reset_progress),
        )
        .route(
            "/api/admin/media/{id}/history",
            get(admin_media::item_history),
        )
        .route("/api/admin/media/{id}/xml", get(admin_media::item_xml))
        .route(
            "/api/admin/media/{id}/unmatch",
            post(admin_ext::unmatch_media),
        )
        .route(
            "/api/admin/media/{id}/artwork",
            post(admin_ext::set_media_artwork).delete(admin_media::delete_artwork),
        )
        .route(
            "/api/admin/media/{id}/artwork/upload",
            post(admin_media::upload_artwork)
                .delete(admin_media::delete_uploaded_artwork)
                .layer(axum::extract::DefaultBodyLimit::max(15 * 1024 * 1024)),
        )
        .route(
            "/api/admin/media/{id}/artwork/file",
            get(admin_media::serve_artwork_candidate_file),
        )
        .route(
            "/api/admin/media/{id}/artwork/select",
            put(admin_media::select_artwork_candidate),
        )
        .route(
            "/api/admin/media/{id}/artwork/candidates",
            get(admin_media::artwork_candidates),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}",
            delete(admin_media::delete_media_file),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/download",
            get(admin_media::download_media_file).head(admin_media::download_media_file),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/streams",
            put(admin_media::set_stream_prefs),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles",
            get(admin_media::list_file_subtitles),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/upload",
            post(admin_media::upload_subtitle)
                .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/rescan",
            post(admin_media::rescan_subtitles),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/search",
            get(admin_media::search_online_subtitles),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/download-online",
            post(admin_media::download_online_subtitle),
        )
        .route(
            "/api/admin/media/{id}/subtitles/summary",
            get(admin_media::subtitle_coverage_summary),
        )
        .route(
            "/api/admin/media/{id}/subtitles/batch-download",
            post(admin_media::start_batch_subtitle_download),
        )
        .route(
            "/api/admin/media/{id}/subtitles/pack/preview",
            post(admin_media::preview_subtitle_pack)
                .layer(axum::extract::DefaultBodyLimit::max(55 * 1024 * 1024)),
        )
        .route(
            "/api/admin/media/{id}/subtitles/pack/apply",
            post(admin_media::apply_subtitle_pack),
        )
        .route(
            "/api/admin/subtitles/jobs/{job_id}",
            get(admin_media::get_subtitle_batch_job),
        )
        .route(
            "/api/admin/subtitles/jobs/{job_id}/cancel",
            post(admin_media::cancel_subtitle_batch_job),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/{sub_index}",
            put(admin_media::update_subtitle).delete(admin_media::delete_subtitle),
        )
        .route(
            "/api/admin/media/{id}/files/{file_id}/subtitles/{sub_index}/download",
            get(admin_media::download_subtitle).head(admin_media::download_subtitle),
        )
        .route(
            "/api/admin/maintenance/optimize-db",
            post(admin_ext::maintenance_optimize_db),
        )
        .route(
            "/api/admin/maintenance/clean-bundles",
            post(admin_ext::maintenance_clean_bundles),
        )
        .route(
            "/api/admin/maintenance/empty-trash",
            post(admin_ext::maintenance_empty_trash),
        )
        .route(
            "/api/admin/maintenance/backup-db",
            post(admin_ext::maintenance_backup_db),
        )
        .route(
            "/api/admin/maintenance/backups",
            get(admin_ext::maintenance_list_backups),
        )
        .route(
            "/api/admin/maintenance/restore-db",
            post(admin_ext::maintenance_restore_db),
        )
        .route(
            "/api/admin/maintenance/restore-db/upload",
            post(admin_ext::maintenance_restore_db_upload)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/admin/audit", get(admin_ext::audit_library))
        .route(
            "/api/admin/migration/progress/export",
            get(admin_ext::export_progress),
        )
        .route(
            "/api/admin/migration/progress/import",
            post(admin_ext::import_progress)
                .layer(axum::extract::DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .route(
            "/api/admin/diagnostics/logs/download",
            get(admin_ext::download_logs),
        )
        .route(
            "/api/admin/diagnostics/database/download",
            get(admin_ext::download_database),
        )
        .route("/api/admin/network/test-agent", post(admin_ext::test_agent))
        .route("/api/admin/network/test-remote", post(admin_ext::test_remote))
        .route("/api/admin/download-ticket", post(admin_ext::issue_download_ticket))
        // GitHub 自动更新
        .route("/api/admin/updater/status", get(admin_ext::updater_status))
        .route("/api/admin/updater/check", post(admin_ext::updater_check))
        .route("/api/admin/updater/install", post(admin_ext::updater_install))
        .route("/api/admin/updater/download", get(admin_ext::updater_download))
        .route(
            "/api/admin/updater/upload",
            post(admin_ext::updater_upload)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/admin/updater/log", get(admin_ext::updater_log))
        // 原生 Plex API（XML/JSON + WS）
        .merge(plex_router())
        // Jellyfin / Emby Direct Mode API（根路径 + /emby + /jellyfin 前缀）
        .merge(jellyfin_router())
        .nest("/emby", jellyfin_router())
        .nest("/jellyfin", jellyfin_router())
        .route(
            "/favicon.ico",
            head(web::favicon_ico).get(web::favicon_ico),
        )
        .layer(
            tower_http::compression::CompressionLayer::new()
                .gzip(true)
                .compress_when(|_status, _version, headers: &http::HeaderMap, _extensions: &http::Extensions| {
                    let ct = headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    !(ct.starts_with("video/")
                        || ct.starts_with("audio/")
                        || ct.starts_with("image/")
                        || ct.starts_with("application/octet-stream")
                        || ct.starts_with("text/event-stream"))
                }),
        )
        .layer(middleware::from_fn(access_log_middleware))
        .layer(
            CorsLayer::new()
                .allow_origin(tower_http::cors::AllowOrigin::predicate(|origin, _req| {
                    let Ok(s) = origin.to_str() else {
                        return false;
                    };
                    let Ok(parsed) = reqwest::Url::parse(s.trim()) else {
                        return false;
                    };
                    if !matches!(parsed.scheme(), "http" | "https") {
                        return false;
                    }
                    let Some(host) = parsed.host_str() else {
                        return false;
                    };
                    let bare = host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_ascii_lowercase();
                    if bare == "localhost" || bare.ends_with(".local") {
                        return true;
                    }
                    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
                        return crate::core::net_guard::is_forbidden_outbound_ip(ip);
                    }
                    false
                }))
                .allow_methods(tower_http::cors::Any)
                .allow_headers(tower_http::cors::Any),
        )
        .layer(
            TraceLayer::new_for_http().make_span_with(|req: &http::Request<_>| {
                tracing::info_span!(
                    "http",
                    method = %req.method(),
                    path = %req.uri().path()
                )
            }),
        )
        .with_state(state)
}
