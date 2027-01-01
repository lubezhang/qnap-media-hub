use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::Path;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::api::{json_error, require_user, AppState};
use crate::auth::acl;
use crate::core::probe;

const STREAM_CHUNK_SIZE: usize = 512 * 1024;
const MAX_SUBTITLE_CONVERT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_IMAGE_DECODE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn snap_thumb_dim(raw: u32) -> u32 {
    const BUCKETS: &[u32] = &[120, 240, 320, 480, 640, 960, 1280, 1920];
    let clamped = raw.clamp(32, 1920);
    *BUCKETS.iter().find(|&&b| b >= clamped).unwrap_or(&1920)
}

fn photo_transcode_sem() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SEM.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
}

/// 统一缩略图缩放与磁盘缓存（带源文件 mtime/size 指纹、信号量内 DCL 与临时文件原子 rename）。
pub(crate) async fn serve_resized_image_cached(
    paths: &crate::config::AppPaths,
    src_path: &str,
    width: u32,
    height: u32,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let w = snap_thumb_dim(width);
    let h = snap_thumb_dim(height);
    let src_meta = match tokio::fs::metadata(src_path).await {
        Ok(m) if m.is_file() => m,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let src_size = src_meta.len();
    let src_mtime_ms = src_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let cache_dir = paths.images_dir.join("thumbs");
    let cache_key = crate::db::stable_id(&format!("{src_path}:{src_size}:{src_mtime_ms}:{w}x{h}"));
    let cache_jpg = cache_dir.join(format!("{cache_key}.jpg"));
    let cache_png = cache_dir.join(format!("{cache_key}.png"));
    let etag = format!("\"{cache_key}\"");

    if tokio::fs::try_exists(&cache_jpg).await.unwrap_or(false) {
        return serve_file_with_range(
            &cache_jpg,
            method,
            headers,
            "image/jpeg",
            etag,
            Some("public, max-age=604800"),
        )
        .await
        .0;
    }
    if tokio::fs::try_exists(&cache_png).await.unwrap_or(false) {
        return serve_file_with_range(
            &cache_png,
            method,
            headers,
            "image/png",
            etag,
            Some("public, max-age=604800"),
        )
        .await
        .0;
    }

    // 超大原图跳过解码直接回源，避免低内存 ARM64 OOM
    if src_size > MAX_IMAGE_DECODE_BYTES {
        return serve_file_with_range(
            Path::new(src_path),
            method,
            headers,
            mime_guess::from_path(src_path).first_or_octet_stream().as_ref(),
            format!("\"{cache_key}-raw\""),
            Some("public, max-age=86400"),
        )
        .await
        .0;
    }

    let Ok(_permit) = photo_transcode_sem().acquire().await else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "缩略图队列繁忙");
    };

    // Double-Checked Locking：避免并发请求重复解码同一图片
    if tokio::fs::try_exists(&cache_jpg).await.unwrap_or(false) {
        return serve_file_with_range(
            &cache_jpg,
            method,
            headers,
            "image/jpeg",
            etag,
            Some("public, max-age=604800"),
        )
        .await
        .0;
    }
    if tokio::fs::try_exists(&cache_png).await.unwrap_or(false) {
        return serve_file_with_range(
            &cache_png,
            method,
            headers,
            "image/png",
            etag,
            Some("public, max-age=604800"),
        )
        .await
        .0;
    }

    let raw_bytes = match tokio::fs::read(src_path).await {
        Ok(b) => b,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    let resized = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, bool), String> {
        let img = image::load_from_memory(&raw_bytes).map_err(|e| e.to_string())?;
        let thumb = img.resize(w, h, image::imageops::FilterType::Triangle);
        let mut buf = std::io::Cursor::new(Vec::new());
        if thumb.color().has_alpha() {
            thumb
                .write_to(&mut buf, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            Ok((buf.into_inner(), true))
        } else {
            image::DynamicImage::ImageRgb8(thumb.to_rgb8())
                .write_to(&mut buf, image::ImageFormat::Jpeg)
                .map_err(|e| e.to_string())?;
            Ok((buf.into_inner(), false))
        }
    })
    .await;

    match resized {
        Ok(Ok((out_bytes, is_png))) => {
            let _ = tokio::fs::create_dir_all(&cache_dir).await;
            let (cache_file, content_type) = if is_png {
                (&cache_png, "image/png")
            } else {
                (&cache_jpg, "image/jpeg")
            };
            let tmp_file =
                cache_dir.join(format!(".{cache_key}.{}.tmp", uuid::Uuid::new_v4().simple()));
            if tokio::fs::write(&tmp_file, &out_bytes).await.is_ok()
                && tokio::fs::rename(&tmp_file, cache_file).await.is_err()
            {
                let _ = tokio::fs::remove_file(&tmp_file).await;
            }
            if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
                if inm.trim() == etag {
                    return Response::builder()
                        .status(StatusCode::NOT_MODIFIED)
                        .header(header::ETAG, etag)
                        .body(Body::empty())
                        .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
                }
            }
            let len = out_bytes.len();
            let body = if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(out_bytes)
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
                .header(header::CONTENT_LENGTH, len.to_string())
                .header(header::ETAG, etag)
                .header(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=604800"),
                )
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        _ => {
            serve_file_with_range(
                Path::new(src_path),
                method,
                headers,
                mime_guess::from_path(src_path).first_or_octet_stream().as_ref(),
                format!("\"{cache_key}-raw\""),
                Some("public, max-age=3600"),
            )
            .await
            .0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64, // inclusive
}

fn parse_single_range(range_header: &str, total_size: u64) -> Option<Result<ByteRange, ()>> {
    let s = range_header.trim();
    let spec = s.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;

    if total_size == 0 {
        return Some(Err(()));
    }

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let start = total_size.saturating_sub(suffix);
        return Some(Ok(ByteRange {
            start,
            end: total_size - 1,
        }));
    }

    let start: u64 = start_s.parse().ok()?;
    if start >= total_size {
        return Some(Err(()));
    }
    let end = if end_s.is_empty() {
        total_size - 1
    } else {
        let parsed: u64 = end_s.parse().ok()?;
        if parsed < start {
            return Some(Err(()));
        }
        parsed.min(total_size - 1)
    };
    Some(Ok(ByteRange { start, end }))
}

fn video_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mkv") => "video/x-matroska",
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("ts") | Some("m2ts") | Some("mts") => "video/mp2t",
        Some("avi") => "video/x-msvideo",
        Some("webm") => "video/webm",
        Some("wmv") => "video/x-ms-wmv",
        Some("flv") => "video/x-flv",
        Some("mpg") | Some("mpeg") => "video/mpeg",
        _ => "application/octet-stream",
    }
}

fn subtitle_content_type(format: &str) -> &'static str {
    match format.to_ascii_lowercase().as_str() {
        "srt" | "subrip" => "application/x-subrip; charset=utf-8",
        "ass" | "ssa" => "text/x-ssa; charset=utf-8",
        "vtt" | "webvtt" => "text/vtt; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SubtitleStreamTail {
    Stream { format: String },
    HlsPlaylist,
}

/// 解析 Jellyfin 字幕流路径尾段，支持 `Stream.{format}`、`{startPositionTicks}/Stream.{format}` 与 `subtitles.m3u8`（忽略大小写）。
fn parse_subtitle_stream_tail(tail: &str) -> Option<SubtitleStreamTail> {
    let trimmed = tail.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("subtitles.m3u8") {
        return Some(SubtitleStreamTail::HlsPlaylist);
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    let last = match parts.as_slice() {
        [last] => *last,
        [ticks, last] if ticks.parse::<i64>().is_ok() => *last,
        _ => return None,
    };
    if last.len() <= 7 || !last[..7].eq_ignore_ascii_case("stream.") {
        return None;
    }
    let fmt = &last[7..];
    if fmt.is_empty() || !fmt.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(SubtitleStreamTail::Stream {
        format: fmt.to_ascii_lowercase(),
    })
}

fn ensure_vtt_timestamp_map(vtt: String) -> String {
    if vtt.contains("X-TIMESTAMP-MAP=") {
        return vtt;
    }
    const TIME_MAP: &str = "X-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n";
    let clean = vtt.trim_start_matches('\u{feff}');
    if let Some(rest) = clean.strip_prefix("WEBVTT\r\n") {
        format!("WEBVTT\n{TIME_MAP}{rest}")
    } else if let Some(rest) = clean.strip_prefix("WEBVTT\n") {
        format!("WEBVTT\n{TIME_MAP}{rest}")
    } else if let Some(rest) = clean.strip_prefix("WEBVTT") {
        format!("WEBVTT\n{TIME_MAP}\n{}", rest.trim_start())
    } else {
        format!("WEBVTT\n{TIME_MAP}\n{clean}")
    }
}

pub async fn serve_file_with_range(
    path: &Path,
    method: &Method,
    headers: &HeaderMap,
    content_type: &str,
    etag: String,
    cache_control: Option<&str>,
) -> (Response, u64) {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => m,
        _ => return (json_error(StatusCode::NOT_FOUND, "文件不存在"), 0),
    };
    let total_size = meta.len();

    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim() == etag {
            let r = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, etag)
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
            return (r, 0);
        }
    }

    let range_req = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| parse_single_range(r, total_size));

    let (status, range_opt, body_len) = match range_req {
        Some(Err(())) => {
            let r = Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            return (r, 0);
        }
        Some(Ok(r)) => (StatusCode::PARTIAL_CONTENT, Some(r), r.end - r.start + 1),
        None => (StatusCode::OK, None, total_size),
    };

    let mut builder = Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        )
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, body_len.to_string())
        .header(header::ETAG, etag);

    if let Some(r) = range_opt {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", r.start, r.end, total_size),
        );
    }
    if let Some(cc) = cache_control {
        builder = builder.header(header::CACHE_CONTROL, cc);
    }

    if method == Method::HEAD {
        let r = builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        return (r, 0);
    }

    let mut file = match File::open(path).await {
        Ok(f) => f,
        Err(_) => return (json_error(StatusCode::NOT_FOUND, "打开媒体文件失败"), 0),
    };

    if let Some(r) = range_opt {
        if file.seek(SeekFrom::Start(r.start)).await.is_err() {
            return (json_error(StatusCode::INTERNAL_SERVER_ERROR, "定位文件偏移失败"), 0);
        }
        let limited = file.take(body_len);
        let stream = ReaderStream::with_capacity(limited, STREAM_CHUNK_SIZE);
        let resp = builder
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        (resp, body_len)
    } else {
        let stream = ReaderStream::with_capacity(file, STREAM_CHUNK_SIZE);
        let resp = builder
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        (resp, body_len)
    }
}

struct StreamByteFlusher {
    sessions: crate::core::events::SessionTracker,
    db: crate::db::Database,
    user_id: String,
    item_id: String,
    pending: u64,
}

impl StreamByteFlusher {
    const FLUSH_THRESHOLD: u64 = 512 * 1024;

    fn record(&mut self, n: u64) {
        self.pending = self.pending.saturating_add(n);
        if self.pending >= Self::FLUSH_THRESHOLD {
            let chunk = self.pending;
            self.pending = 0;
            self.sessions
                .add_bytes_sent(&self.db, &self.user_id, &self.item_id, chunk as i64);
        }
    }
}

impl Drop for StreamByteFlusher {
    fn drop(&mut self) {
        if self.pending > 0 {
            let chunk = self.pending;
            self.pending = 0;
            self.sessions
                .add_bytes_sent(&self.db, &self.user_id, &self.item_id, chunk as i64);
        }
    }
}

fn wrap_counted_stream<S>(
    stream: S,
    sessions: crate::core::events::SessionTracker,
    db: crate::db::Database,
    user_id: String,
    item_id: String,
) -> Body
where
    S: futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + 'static,
{
    use futures_util::StreamExt;
    let mut flusher = StreamByteFlusher {
        sessions,
        db,
        user_id,
        item_id,
        pending: 0,
    };
    let counted = stream.inspect(move |res| {
        if let Ok(buf) = res {
            flusher.record(buf.len() as u64);
        }
    });
    Body::from_stream(counted)
}

/// 附带真实流式字节计数的 Range 文件下发：按实际发送给客户端的 chunk 累计 `bytes_sent`，
/// 避免建立流瞬间就计入整个 `body_len` 导致 Seek/中断时流量统计严重虚高。
#[allow(clippy::too_many_arguments)]
pub async fn serve_file_with_range_tracked(
    path: &Path,
    method: &Method,
    headers: &HeaderMap,
    content_type: &str,
    etag: String,
    cache_control: Option<&str>,
    sessions: crate::core::events::SessionTracker,
    db: crate::db::Database,
    user_id: String,
    item_id: String,
) -> Response {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => m,
        _ => return json_error(StatusCode::NOT_FOUND, "媒体文件不存在或不可读"),
    };
    let total_len = meta.len();

    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.trim() == etag {
            return Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, etag)
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
        }
    }

    let range_opt = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(raw) => match parse_single_range(raw, total_len) {
            Some(Ok(r)) => Some(r),
            Some(Err(())) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            }
            None => None,
        },
        None => None,
    };

    let (status, body_len) = match range_opt {
        Some(r) => (StatusCode::PARTIAL_CONTENT, r.end - r.start + 1),
        None => (StatusCode::OK, total_len),
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, body_len.to_string())
        .header(header::ETAG, etag);
    if let Some(cc) = cache_control {
        builder = builder.header(header::CACHE_CONTROL, cc);
    }
    if let Some(r) = range_opt {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", r.start, r.end, total_len),
        );
    }

    if *method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let mut file = match File::open(path).await {
        Ok(f) => f,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "打开媒体文件失败"),
    };

    if let Some(r) = range_opt {
        if file.seek(SeekFrom::Start(r.start)).await.is_err() {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "定位文件偏移失败");
        }
        let limited = file.take(body_len);
        let stream = ReaderStream::with_capacity(limited, STREAM_CHUNK_SIZE);
        builder
            .body(wrap_counted_stream(stream, sessions, db, user_id, item_id))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    } else {
        let stream = ReaderStream::with_capacity(file, STREAM_CHUNK_SIZE);
        builder
            .body(wrap_counted_stream(stream, sessions, db, user_id, item_id))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    }
}

pub async fn stream_video(
    State(state): State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if item_id.starts_with("extra_") {
        let Some(ex) = state.db.get_media_extra(&item_id).ok().flatten() else {
            return json_error(StatusCode::NOT_FOUND, "未找到花絮文件");
        };
        if !acl::can_access_library(&state.db, &user, &ex.library_id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该花絮");
        }
        let path = Path::new(&ex.path);
        let ct = video_content_type(path);
        let etag = format!("\"{}-{}\"", ex.size, ex.mtime_ms);
        return serve_file_with_range_tracked(
            path,
            &method,
            &headers,
            ct,
            etag,
            None,
            state.sessions.clone(),
            state.db.clone(),
            user.id,
            ex.item_id,
        )
        .await;
    }
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    // 支持按 mediaSourceId 精确选文件，或取该条目默认最大版本
    let file_rec = if let Some(ms_id) = query
        .get("MediaSourceId")
        .or_else(|| query.get("mediaSourceId"))
    {
        state
            .db
            .get_media_file_by_id(ms_id)
            .ok()
            .flatten()
            .filter(|f| f.item_id == item_id)
    } else {
        None
    }
    .or_else(|| {
        state
            .db
            .list_media_files_for_item(&item_id)
            .ok()
            .and_then(|mut v| v.drain(..).next())
    });

    let Some(file) = file_rec else {
        return json_error(StatusCode::NOT_FOUND, "未找到对应的媒体文件");
    };
    let path = Path::new(&file.path);
    let ct = video_content_type(path);
    let etag = format!("\"{}-{}\"", file.size, file.mtime_ms);
    serve_file_with_range_tracked(
        path,
        &method,
        &headers,
        ct,
        etag,
        None,
        state.sessions.clone(),
        state.db.clone(),
        user.id,
        item_id,
    )
    .await
}

fn decode_subtitle_to_utf8(bytes: &[u8], fmt: &str, lang_hint: Option<&str>) -> String {
    match crate::core::subtitle_pack::normalize_subtitle_bytes_with_hint(bytes, fmt, lang_hint) {
        Ok(utf8) => String::from_utf8(utf8)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub async fn stream_subtitle(
    State(state): State<AppState>,
    AxumPath((item_id, media_source_id, index_str, tail)): AxumPath<(String, String, String, String)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(parsed_tail) = parse_subtitle_stream_tail(&tail) else {
        return json_error(StatusCode::NOT_FOUND, "无效的字幕流路径");
    };
    // 兼容 Infuse/外部播放器直拉 DeliveryUrl（无认证头），同时若请求携带 Token 则严格校验有效性及 ACL
    let auth_info = crate::auth::extract_client_auth(&headers, &query);
    if auth_info.token.is_some() {
        let user = match require_user(&state, &headers, &query) {
            Ok(u) => u,
            Err(resp) => return resp,
        };
        if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该字幕");
        }
    } else if !matches!(state.db.get_media_item(&item_id), Ok(Some(_))) {
        return json_error(StatusCode::NOT_FOUND, "未找到媒体条目");
    }

    let Ok(sub_index) = index_str.parse::<i32>() else {
        return json_error(StatusCode::BAD_REQUEST, "无效字幕索引");
    };

    // 严格校验 media_source_id 归属当前 item_id；仅当客户端传入 item_id 自身（含去连字符形式）时才按条目回退查找
    let found = match state.db.get_media_file_by_id(&media_source_id) {
        Ok(Some(file)) if file.item_id == item_id => state
            .db
            .get_subtitle(&file.id, sub_index)
            .ok()
            .flatten()
            .map(|sub| (file, sub)),
        Ok(Some(_)) => return json_error(StatusCode::NOT_FOUND, "未找到外挂字幕"),
        _ => {
            let item_id_compact = item_id.replace('-', "");
            if media_source_id == item_id || media_source_id == item_id_compact {
                state
                    .db
                    .list_media_files_for_item(&item_id)
                    .ok()
                    .and_then(|files| {
                        files.into_iter().find_map(|f| {
                            state
                                .db
                                .get_subtitle(&f.id, sub_index)
                                .ok()
                                .flatten()
                                .map(|sub| (f, sub))
                        })
                    })
            } else {
                None
            }
        }
    };
    let Some((file, sub)) = found else {
        return json_error(StatusCode::NOT_FOUND, "未找到外挂字幕");
    };

    if matches!(parsed_tail, SubtitleStreamTail::HlsPlaylist) {
        let secs = file
            .duration_ms
            .filter(|d| *d > 0)
            .map(|d| ((d + 999) / 1000).max(1))
            .unwrap_or(3600);
        let playlist = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-ALLOW-CACHE:NO\n#EXT-X-TARGETDURATION:{secs}\n#EXTINF:{secs}.000,\n0/Stream.vtt?addVttTimeMap=true\n#EXT-X-ENDLIST\n"
        );
        let body_bytes = playlist.into_bytes();
        let len = body_bytes.len();
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(body_bytes)
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                "application/vnd.apple.mpegurl; charset=utf-8",
            )
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(header::CACHE_CONTROL, "public, max-age=3600")
            .body(body)
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let SubtitleStreamTail::Stream { format: path_fmt } = parsed_tail else {
        unreachable!()
    };
    let req_format = query
        .get("format")
        .or_else(|| query.get("Format"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or(path_fmt);
    let add_vtt_time_map = query
        .get("addVttTimeMap")
        .or_else(|| query.get("AddVttTimeMap"))
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));

    let path = Path::new(&sub.path);
    let src_fmt = sub.format.to_ascii_lowercase();
    let etag = format!("\"{}-{}-{}\"", sub.size, sub.mtime_ms, req_format);

    if matches!(req_format.as_str(), "vtt" | "webvtt")
        && (matches!(src_fmt.as_str(), "srt" | "ass" | "ssa")
            || (matches!(src_fmt.as_str(), "vtt" | "webvtt") && add_vtt_time_map))
    {
        if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
            if inm.trim() == etag {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, etag)
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
            }
        }
        let meta = match tokio::fs::metadata(path).await {
            Ok(m) if m.is_file() => m,
            _ => return json_error(StatusCode::NOT_FOUND, "读取字幕文件失败"),
        };
        if meta.len() > MAX_SUBTITLE_CONVERT_BYTES {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "字幕文件过大，超过 10MB 上限");
        }
        let bytes = match tokio::fs::read(path).await {
            Ok(b) => b,
            Err(_) => return json_error(StatusCode::NOT_FOUND, "读取字幕文件失败"),
        };
        let text = decode_subtitle_to_utf8(&bytes, &src_fmt, sub.language.as_deref());
        let mut body_str = if matches!(src_fmt.as_str(), "vtt" | "webvtt") {
            text
        } else if src_fmt == "srt" {
            probe::srt_to_webvtt(&text)
        } else {
            probe::ass_to_webvtt(&text)
        };
        if add_vtt_time_map {
            body_str = ensure_vtt_timestamp_map(body_str);
        }
        let body_bytes = body_str.into_bytes();
        let len = body_bytes.len();
        let builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, "public, max-age=3600");
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(body_bytes)
        };
        return builder
            .body(body)
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    if matches!(req_format.as_str(), "srt" | "subrip") && matches!(src_fmt.as_str(), "ass" | "ssa") {
        if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
            if inm.trim() == etag {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(header::ETAG, etag)
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
            }
        }
        let meta = match tokio::fs::metadata(path).await {
            Ok(m) if m.is_file() => m,
            _ => return json_error(StatusCode::NOT_FOUND, "读取字幕文件失败"),
        };
        if meta.len() > MAX_SUBTITLE_CONVERT_BYTES {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "字幕文件过大，超过 10MB 上限");
        }
        let bytes = match tokio::fs::read(path).await {
            Ok(b) => b,
            Err(_) => return json_error(StatusCode::NOT_FOUND, "读取字幕文件失败"),
        };
        let text = decode_subtitle_to_utf8(&bytes, &src_fmt, sub.language.as_deref());
        let body_bytes = probe::ass_to_srt(&text).into_bytes();
        let len = body_bytes.len();
        let builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/x-subrip; charset=utf-8")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, "public, max-age=3600");
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(body_bytes)
        };
        return builder
            .body(body)
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let ct = {
        let c = subtitle_content_type(&req_format);
        if c == "application/octet-stream" {
            subtitle_content_type(&src_fmt)
        } else {
            c
        }
    };
    if matches!(src_fmt.as_str(), "srt" | "ass" | "ssa" | "vtt" | "webvtt")
        && headers.get(header::RANGE).is_none()
    {
        if let Ok(meta) = tokio::fs::metadata(path).await {
            if meta.is_file() && meta.len() <= MAX_SUBTITLE_CONVERT_BYTES {
                if let Ok(bytes) = tokio::fs::read(path).await {
                    let needs_transcode = std::str::from_utf8(&bytes).is_err()
                        || bytes.starts_with(&[0xFF, 0xFE])
                        || bytes.starts_with(&[0xFE, 0xFF]);
                    if needs_transcode {
                        if let Some(inm) =
                            headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok())
                        {
                            if inm.trim() == etag {
                                return Response::builder()
                                    .status(StatusCode::NOT_MODIFIED)
                                    .header(header::ETAG, etag)
                                    .body(Body::empty())
                                    .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
                            }
                        }
                        let body_bytes =
                            decode_subtitle_to_utf8(&bytes, &src_fmt, sub.language.as_deref())
                                .into_bytes();
                        let len = body_bytes.len();
                        let body = if method == Method::HEAD {
                            Body::empty()
                        } else {
                            Body::from(body_bytes)
                        };
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, ct)
                            .header(header::CONTENT_LENGTH, len.to_string())
                            .header(header::ETAG, etag)
                            .header(header::CACHE_CONTROL, "public, max-age=3600")
                            .body(body)
                            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
                    }
                }
            }
        }
    }
    serve_file_with_range(path, &method, &headers, ct, etag, Some("public, max-age=3600"))
        .await
        .0
}

/// 为下载响应附加 Content-Disposition: attachment 头部，复用 Range 零拷贝流式输出。
pub async fn serve_file_download(
    path: &Path,
    filename: &str,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let ct = mime_guess::from_path(path).first_or_octet_stream();
    let etag = match tokio::fs::metadata(path).await {
        Ok(m) => {
            let mtime_ms = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            format!("\"{}-{}-dl\"", m.len(), mtime_ms)
        }
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let (mut resp, _) =
        serve_file_with_range(path, method, headers, ct.as_ref(), etag, None).await;
    if resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT {
        let safe_name = filename.replace('"', "_").replace(['\r', '\n'], "");
        let encoded = urlencoding::encode(&safe_name);
        let disp = format!("attachment; filename=\"{safe_name}\"; filename*=UTF-8''{encoded}");
        if let Ok(hv) = HeaderValue::from_str(&disp) {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
        }
    }
    resp
}

/// 统一 WebVTT 外挂字幕接口：`.vtt` 直出，`.srt`/`.ass`/`.ssa` 纯 Rust 实时转换为 WebVTT（零转码、零外部进程）。
pub async fn stream_subtitle_vtt(
    State(state): State<AppState>,
    AxumPath((item_id, file_id, index_str)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该字幕");
    }
    let idx_clean = index_str.strip_suffix(".vtt").unwrap_or(&index_str);
    let Ok(sub_index) = idx_clean.parse::<i32>() else {
        return json_error(StatusCode::BAD_REQUEST, "无效字幕索引");
    };
    let Some(file) = state.db.get_media_file_by_id(&file_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "媒体文件不存在");
    };
    if file.item_id != item_id {
        return json_error(StatusCode::BAD_REQUEST, "文件不属于该条目");
    }
    let Some(sub) = state.db.get_subtitle(&file_id, sub_index).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "未找到外挂字幕");
    };
    const MAX_SUB_CONVERT_BYTES: u64 = 10 * 1024 * 1024;
    if let Ok(meta) = tokio::fs::metadata(&sub.path).await {
        if meta.len() > MAX_SUB_CONVERT_BYTES {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "字幕文件超过 10MB 转换上限");
        }
    }
    let bytes = match tokio::fs::read(&sub.path).await {
        Ok(b) => b,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "读取字幕文件失败"),
    };
    let fmt = sub.format.to_ascii_lowercase();
    let vtt_body = if fmt == "vtt" {
        decode_subtitle_to_utf8(&bytes, &fmt, sub.language.as_deref())
    } else if fmt == "srt" {
        let text = decode_subtitle_to_utf8(&bytes, &fmt, sub.language.as_deref());
        probe::srt_to_webvtt(&text)
    } else if fmt == "ass" || fmt == "ssa" {
        let text = decode_subtitle_to_utf8(&bytes, &fmt, sub.language.as_deref());
        probe::ass_to_webvtt(&text)
    } else {
        return json_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "纯直连模式仅支持浏览器加载 VTT/SRT/ASS/SSA 字幕，PGS/VobSub 请使用 Infuse 播放",
        );
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(Body::from(vtt_body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn get_item_image(
    State(state): State<AppState>,
    AxumPath((item_id, image_type)): AxumPath<(String, String)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // 也支持 Jellyfin/Infuse 人物头像：item_id 形如 `person_p_0123456789abcdef`
    if let Some(stem) = item_id.strip_prefix("person_") {
        if !stem.is_empty()
            && stem.len() <= 64
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            let images_dir = state.paths.images_dir.clone();
            let stem_owned = stem.to_string();
            let found = tokio::task::spawn_blocking(move || {
                crate::core::find_cached_person_avatar(&images_dir, &stem_owned)
            })
            .await
            .ok()
            .flatten();
            if let Some((path, _url)) = found {
                let mime = mime_guess::from_path(&path).first_or_octet_stream();
                let etag = format!("\"{stem}\"");
                return serve_file_with_range(
                    &path,
                    &method,
                    &headers,
                    mime.as_ref(),
                    etag,
                    Some("public, max-age=604800"),
                )
                .await
                .0;
            }
            // 新规范 person_<stable_id> 反查 media_people 表获取缓存头像文件名
            if let Some(thumb_url) = state.db.get_person_thumb_by_id(&item_id) {
                if let Some(fname) = thumb_url.strip_prefix("/Images/People/") {
                    if crate::core::is_safe_person_filename(fname) {
                        let path = state.paths.images_dir.join("people").join(fname);
                        if path.is_file() {
                            let mime = mime_guess::from_path(&path).first_or_octet_stream();
                            let etag = format!("\"{fname}\"");
                            return serve_file_with_range(
                                &path,
                                &method,
                                &headers,
                                mime.as_ref(),
                                etag,
                                Some("public, max-age=604800"),
                            )
                            .await
                            .0;
                        }
                    }
                }
            }
        }
        return StatusCode::NOT_FOUND.into_response();
    }

    let req_w = query
        .get("maxWidth")
        .or_else(|| query.get("maxwidth"))
        .or_else(|| query.get("width"))
        .and_then(|s| s.parse::<u32>().ok());
    let req_h = query
        .get("maxHeight")
        .or_else(|| query.get("maxheight"))
        .or_else(|| query.get("height"))
        .and_then(|s| s.parse::<u32>().ok());
    let has_tag = query.contains_key("tag") || query.contains_key("v");
    let cache_ctrl = if has_tag {
        "public, max-age=604800"
    } else {
        "public, max-age=86400, stale-while-revalidate=604800"
    };

    // 优先查 media_items（命中率 99%+），未命中再兜底 collections
    if let Some(item) = state.db.get_media_item(&item_id).ok().flatten() {
        let path_str = match image_type.to_ascii_lowercase().as_str() {
            "primary" => item.image_paths.primary.or(item.image_paths.thumb),
            "backdrop" => item.image_paths.backdrop,
            "logo" | "clearlogo" => item.image_paths.logo,
            "thumb" => item.image_paths.thumb.or(item.image_paths.backdrop),
            _ => None,
        };
        // 季/集无图时回退到所属剧集海报
        let path_str = path_str.or_else(|| {
            if let Some(sid) = &item.series_id {
                if let Ok(Some(series)) = state.db.get_media_item(sid) {
                    return match image_type.to_ascii_lowercase().as_str() {
                        "backdrop" => series.image_paths.backdrop,
                        "logo" | "clearlogo" => series.image_paths.logo,
                        _ => series.image_paths.primary,
                    };
                }
            }
            None
        });

        let Some(p_str) = path_str else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if req_w.is_some() || req_h.is_some() {
            let w = req_w.unwrap_or_else(|| req_h.unwrap_or(640));
            let h = req_h.unwrap_or_else(|| req_w.unwrap_or(960));
            return serve_resized_image_cached(&state.paths, &p_str, w, h, &method, &headers).await;
        }
        let path = Path::new(&p_str);
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let etag = format!(
            "\"{}-{}-{}\"",
            item.id,
            image_type.to_ascii_lowercase(),
            item.updated_at
        );
        return serve_file_with_range(
            path,
            &method,
            &headers,
            mime.as_ref(),
            etag,
            Some(cache_ctrl),
        )
        .await
        .0;
    }

    // 合集封面兜底
    if let Ok(Some(col)) = state.db.get_collection(&item_id) {
        if let Some(p_str) = col.poster_path {
            if req_w.is_some() || req_h.is_some() {
                let w = req_w.unwrap_or_else(|| req_h.unwrap_or(640));
                let h = req_h.unwrap_or_else(|| req_w.unwrap_or(960));
                return serve_resized_image_cached(&state.paths, &p_str, w, h, &method, &headers)
                    .await;
            }
            let path = Path::new(&p_str);
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let etag = format!("\"{}-col\"", col.id);
            return serve_file_with_range(
                path,
                &method,
                &headers,
                mime.as_ref(),
                etag,
                Some("public, max-age=86400"),
            )
            .await
            .0;
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    json_error(StatusCode::NOT_FOUND, "条目不存在")
}

pub async fn get_item_image_indexed(
    state: State<AppState>,
    AxumPath((item_id, image_type, _index)): AxumPath<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_item_image(state, AxumPath((item_id, image_type)), method, headers, query).await
}

pub async fn get_person_image(
    State(state): State<AppState>,
    AxumPath(filename): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if !crate::core::is_safe_person_filename(&filename) {
        return json_error(StatusCode::BAD_REQUEST, "非法的人物头像文件名");
    }
    let path = state.paths.images_dir.join("people").join(&filename);
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let etag = format!("\"{filename}\"");
    serve_file_with_range(
        &path,
        &method,
        &headers,
        mime.as_ref(),
        etag,
        Some("public, max-age=604800"),
    )
    .await
    .0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges_correctly() {
        assert_eq!(
            parse_single_range("bytes=0-15", 100),
            Some(Ok(ByteRange { start: 0, end: 15 }))
        );
        assert_eq!(
            parse_single_range("bytes=50-", 100),
            Some(Ok(ByteRange { start: 50, end: 99 }))
        );
        assert_eq!(
            parse_single_range("bytes=-10", 100),
            Some(Ok(ByteRange { start: 90, end: 99 }))
        );
        assert_eq!(parse_single_range("bytes=100-120", 100), Some(Err(())));
    }

    #[test]
    fn parses_subtitle_stream_tails() {
        assert_eq!(
            parse_subtitle_stream_tail("Stream.ssa"),
            Some(SubtitleStreamTail::Stream {
                format: "ssa".into()
            })
        );
        assert_eq!(
            parse_subtitle_stream_tail("0/Stream.ssa"),
            Some(SubtitleStreamTail::Stream {
                format: "ssa".into()
            })
        );
        assert_eq!(
            parse_subtitle_stream_tail("123456/stream.SRT"),
            Some(SubtitleStreamTail::Stream {
                format: "srt".into()
            })
        );
        assert_eq!(
            parse_subtitle_stream_tail("Stream.vtt"),
            Some(SubtitleStreamTail::Stream {
                format: "vtt".into()
            })
        );
        assert_eq!(
            parse_subtitle_stream_tail("subtitles.m3u8"),
            Some(SubtitleStreamTail::HlsPlaylist)
        );
        assert_eq!(
            parse_subtitle_stream_tail("Subtitles.M3U8"),
            Some(SubtitleStreamTail::HlsPlaylist)
        );
        assert_eq!(parse_subtitle_stream_tail("abc/Stream.ssa"), None);
        assert_eq!(parse_subtitle_stream_tail("0/1/Stream.ssa"), None);
        assert_eq!(parse_subtitle_stream_tail("other.ssa"), None);
        assert_eq!(parse_subtitle_stream_tail("0/Stream."), None);
        assert_eq!(parse_subtitle_stream_tail("0/Stream.ssa?bad"), None);
    }
}
