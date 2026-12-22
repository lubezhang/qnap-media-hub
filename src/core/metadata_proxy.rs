use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::CorsLayer;

const ALLOWED_IMAGE_SIZES: &[&str] = &[
    "w92", "w154", "w185", "w300", "w342", "w500", "w780", "w1280", "original",
];

#[derive(Debug, Clone)]
pub struct MetadataProxyConfig {
    pub tmdb_api_key: String,
    pub tmdb_api_base: String,
    pub tmdb_image_base: String,
    pub proxy_token: Option<String>,
    pub http_proxy: Option<String>,
}

#[derive(Clone)]
struct ProxyState {
    http: Client,
    api_key: String,
    api_base: String,
    image_base: String,
    proxy_token: Option<String>,
}

#[derive(Deserialize)]
struct TmdbProxyQuery {
    uri: String,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: Option<String>,
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_safe_ext_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_allowed_tmdb_path(path: &str) -> bool {
    let trimmed = path.trim_start_matches('/');
    let segs: Vec<&str> = trimmed.split('/').collect();
    match segs.as_slice() {
        ["configuration"] => true,
        ["search", "movie"] | ["search", "tv"] => true,
        ["movie", id] if is_all_digits(id) => true,
        ["movie", id, "images"] | ["movie", id, "external_ids"] if is_all_digits(id) => true,
        ["tv", id] if is_all_digits(id) => true,
        ["tv", id, "images"] | ["tv", id, "external_ids"] if is_all_digits(id) => true,
        ["tv", id, "season", s] if is_all_digits(id) && is_all_digits(s) => true,
        ["tv", id, "season", s, "episode", e]
            if is_all_digits(id) && is_all_digits(s) && is_all_digits(e) =>
        {
            true
        }
        ["find", ext_id] if is_safe_ext_id(ext_id) => true,
        _ => false,
    }
}

/// 严格校验 `/services/tmdb?uri=...` 传入的相对 URI，防止 SSRF 与客户端覆盖服务端密钥。
pub fn validate_tmdb_uri(raw_uri: &str) -> Result<(String, Vec<(String, String)>), &'static str> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return Err("uri 参数不能为空");
    }
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        return Err("uri 必须是以单斜杠开头的相对路径");
    }
    if trimmed.contains('\\')
        || trimmed.contains('@')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err("uri 包含非法字符");
    }
    let (path, raw_query) = match trimmed.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (trimmed, None),
    };
    if path.contains("..") || path.contains("//") || !is_allowed_tmdb_path(path) {
        return Err("不支持的 TMDB 接口路径");
    }

    let mut params = Vec::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
            let k = urlencoding::decode(k_raw)
                .map_err(|_| "查询参数键编码非法")?
                .into_owned();
            // 强制剥离客户端传入的 api_key，避免覆盖服务端密钥
            if k.eq_ignore_ascii_case("api_key") {
                continue;
            }
            let v = urlencoding::decode(v_raw)
                .map_err(|_| "查询参数值编码非法")?
                .into_owned();
            params.push((k, v));
        }
    }

    Ok((path.to_string(), params))
}

/// 校验图片代理请求的尺寸与文件名，防止路径穿越与 SSRF。
pub fn validate_image_request(size: &str, file: &str) -> Result<(), &'static str> {
    if !ALLOWED_IMAGE_SIZES.contains(&size) {
        return Err("不支持的图片尺寸");
    }
    let clean = file.trim_start_matches('/');
    if clean.is_empty() || clean.len() > 128 {
        return Err("图片文件名长度非法");
    }
    if clean.contains('/') || clean.contains('\\') || clean.contains("..") {
        return Err("图片文件名包含非法路径");
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return Err("图片文件名包含非法字符");
    }
    Ok(())
}

fn check_proxy_token(
    expected: Option<&str>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(v) = headers.get("x-proxy-token").and_then(|h| h.to_str().ok()) {
        if v.trim() == exp {
            return true;
        }
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        if let Some(rest) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        {
            if rest.trim() == exp {
                return true;
            }
        }
    }
    if let Some(q) = query_token {
        if q.trim() == exp {
            return true;
        }
    }
    false
}

fn json_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

pub fn build_proxy_router(cfg: MetadataProxyConfig) -> Result<Router, String> {
    let api_key = cfg.tmdb_api_key.trim().to_string();
    if api_key.is_empty() {
        return Err("TMDB_API_KEY 不能为空".to_string());
    }
    let api_base = cfg.tmdb_api_base.trim().trim_end_matches('/').to_string();
    let image_base = cfg.tmdb_image_base.trim().trim_end_matches('/').to_string();
    if api_base.is_empty() || image_base.is_empty() {
        return Err("TMDB API/Image Base URL 不能为空".to_string());
    }

    let mut builder = Client::builder().timeout(Duration::from_secs(20));
    if let Some(proxy_str) = cfg.http_proxy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = reqwest::Proxy::all(proxy_str)
            .map_err(|e| format!("代理配置无效: {e}"))?;
        builder = builder.proxy(proxy);
    }
    let http = builder
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    let state = Arc::new(ProxyState {
        http,
        api_key,
        api_base,
        image_base,
        proxy_token: cfg
            .proxy_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    });

    Ok(Router::new()
        .route("/health", get(health_handler))
        .route("/services/tmdb", get(tmdb_proxy_handler))
        .route(
            "/services/tmdb/image/{size}/{*file}",
            get(tmdb_image_proxy_handler),
        )
        .layer(CorsLayer::permissive())
        .with_state(state))
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "service": "qnap-infuse-metadata-proxy",
        "protocol": "plex-services-tmdb"
    }))
}

async fn tmdb_proxy_handler(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Query(query): Query<TmdbProxyQuery>,
) -> Response {
    if !check_proxy_token(
        state.proxy_token.as_deref(),
        &headers,
        query.token.as_deref(),
    ) {
        return json_error(StatusCode::UNAUTHORIZED, "无效的代理访问口令");
    }

    let (path, mut params) = match validate_tmdb_uri(&query.uri) {
        Ok(v) => v,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    params.push(("api_key".to_string(), state.api_key.clone()));

    let upstream_url = format!("{}{}", state.api_base, path);
    let resp = match state.http.get(&upstream_url).query(&params).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path, error = %e, "元数据代理请求上游 TMDB 失败");
            return json_error(StatusCode::BAD_GATEWAY, "上游 TMDB 请求失败");
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json; charset=utf-8"));
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(_) => return json_error(StatusCode::BAD_GATEWAY, "读取上游 TMDB 响应失败"),
    };

    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_TYPE, content_type);
    if status.is_success() {
        out.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
    }
    out
}

async fn tmdb_image_proxy_handler(
    State(state): State<Arc<ProxyState>>,
    AxumPath((size, file)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Response {
    if !check_proxy_token(
        state.proxy_token.as_deref(),
        &headers,
        query.token.as_deref(),
    ) {
        return json_error(StatusCode::UNAUTHORIZED, "无效的代理访问口令");
    }

    let clean_file = file.trim_start_matches('/');
    if let Err(msg) = validate_image_request(&size, clean_file) {
        return json_error(StatusCode::BAD_REQUEST, msg);
    }

    let upstream_url = format!("{}/{}/{}", state.image_base, size, clean_file);
    let resp = match state.http.get(&upstream_url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(size = %size, error = %e, "元数据代理拉取 TMDB 图片失败");
            return json_error(StatusCode::BAD_GATEWAY, "上游 TMDB 图片请求失败");
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("image/jpeg"));
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(_) => return json_error(StatusCode::BAD_GATEWAY, "读取上游 TMDB 图片失败"),
    };

    let mut out = Response::new(Body::from(body));
    *out.status_mut() = status;
    out.headers_mut().insert(header::CONTENT_TYPE, content_type);
    if status.is_success() {
        out.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=2592000"),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowed_paths_and_strips_api_key() {
        let (path, params) =
            validate_tmdb_uri("/search/movie?query=%E5%93%AA%E5%90%92&year=2019&api_key=evil")
                .unwrap();
        assert_eq!(path, "/search/movie");
        assert_eq!(
            params,
            vec![
                ("query".to_string(), "哪吒".to_string()),
                ("year".to_string(), "2019".to_string()),
            ]
        );

        assert!(validate_tmdb_uri("/configuration").is_ok());
        assert!(validate_tmdb_uri("/movie/603?append_to_response=credits").is_ok());
        assert!(validate_tmdb_uri("/movie/603/images").is_ok());
        assert!(validate_tmdb_uri("/tv/1396/season/1/episode/2").is_ok());
        assert!(validate_tmdb_uri("/find/tt0133093?external_source=imdb_id").is_ok());
    }

    #[test]
    fn rejects_ssrf_and_disallowed_paths() {
        for bad in [
            "",
            "http://evil.com/movie/603",
            "//evil.com/movie/603",
            "/account",
            "/movie/../etc/passwd",
            "/movie/abc",
            "/tv/1396/season/one",
            "/search/person",
            "/movie/603\\bad",
            "/movie/603@evil.com",
        ] {
            assert!(validate_tmdb_uri(bad).is_err(), "应当拒绝非法 URI: {bad}");
        }
    }

    #[test]
    fn validates_image_requests() {
        assert!(validate_image_request("w185", "abc_123.jpg").is_ok());
        assert!(validate_image_request("original", "poster-1.png").is_ok());
        assert!(validate_image_request("w999", "a.jpg").is_err());
        assert!(validate_image_request("w500", "../secret.jpg").is_err());
        assert!(validate_image_request("w500", "sub/a.jpg").is_err());
        assert!(validate_image_request("w500", "a?x=1.jpg").is_err());
    }
}
