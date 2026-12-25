use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;
use sha2::{Digest, Sha256};

#[derive(Embed)]
#[folder = "web/"]
struct WebAssets;

fn etag_for_asset(path: &str, bytes: &[u8]) -> String {
    static CACHE: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(tag) = g.get(path) {
            return tag.clone();
        }
    }
    let digest = Sha256::digest(bytes);
    let tag = format!("\"{}\"", hex::encode(&digest[..8]));
    if let Ok(mut g) = cache.write() {
        g.insert(path.to_string(), tag.clone());
    }
    tag
}

pub async fn index_html() -> Response {
    serve_asset("index.html", None)
}

pub async fn favicon_ico(headers: HeaderMap) -> Response {
    serve_asset("favicon.ico", Some(&headers))
}

pub async fn static_asset(
    axum::extract::Path(path): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    serve_asset(path.trim_start_matches('/'), Some(&headers))
}

fn serve_asset(path: &str, headers: Option<&HeaderMap>) -> Response {
    match WebAssets::get(path) {
        Some(content) => {
            let etag = etag_for_asset(path, content.data.as_ref());
            if let Some(hdrs) = headers {
                if let Some(inm) = hdrs.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
                    if inm.trim() == etag {
                        return Response::builder()
                            .status(StatusCode::NOT_MODIFIED)
                            .header(header::ETAG, etag)
                            .header(
                                header::CACHE_CONTROL,
                                HeaderValue::from_static("no-cache, must-revalidate"),
                            )
                            .body(Body::empty())
                            .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
                    }
                }
            }
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            Response::builder()
                .status(StatusCode::OK)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(mime.as_ref()).unwrap_or_else(|_| {
                        HeaderValue::from_static("application/octet-stream")
                    }),
                )
                .header(header::ETAG, etag)
                .header(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("no-cache, must-revalidate"),
                )
                .header(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                )
                .header(
                    header::X_FRAME_OPTIONS,
                    HeaderValue::from_static("DENY"),
                )
                .header(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                )
                .header(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; connect-src 'self' ws: wss:; script-src 'self' 'unsafe-inline'"),
                )
                .body(Body::from(content.data.into_owned()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
