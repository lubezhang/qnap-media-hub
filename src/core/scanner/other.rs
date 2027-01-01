use std::path::Path;

use crate::core::probe::ProbeManager;
use crate::core::{nfo, parser};
use crate::db::{now_iso, stable_id, Database, LibraryRecord, MediaFileRecord, MediaItemRecord};

use super::{build_streams_with_optional_probe, file_stat, TICKS_PER_MS};

/// 处理「其他视频 / 家庭视频」媒体库文件：跳过外部刮削，直接按文件名入库。
pub(super) async fn process_other_video(
    db: &Database,
    lib: &LibraryRecord,
    video_path: &Path,
    probe: Option<&ProbeManager>,
) -> Result<bool, String> {
    let path_str = video_path.to_string_lossy().to_string();
    let (size, mtime_ms, fingerprint) = file_stat(video_path)?;
    let seen_at = now_iso();

    if let Some(existing) = db.get_media_file_by_path(&path_str)? {
        if existing.fingerprint == fingerprint {
            let _ = db.touch_media_file_seen(&path_str, &seen_at);
            return Ok(true);
        }
    }

    let raw_stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("未命名视频");
    let clean_title = raw_stem
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title = if clean_title.is_empty() {
        raw_stem.to_string()
    } else {
        clean_title
    };
    let item_id = stable_id(&format!("other:{path_str}"));
    let image_paths = nfo::discover_movie_images(video_path);
    let now = now_iso();

    db.upsert_media_item(&MediaItemRecord {
        id: item_id.clone(),
        library_id: lib.id.clone(),
        parent_id: Some(lib.id.clone()),
        series_id: None,
        item_type: "Movie".to_string(),
        sort_title: title.to_ascii_lowercase(),
        title,
        original_title: None,
        year: None,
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
        genres: vec!["其他视频".to_string()],
        people: vec![],
        studios: vec![],
        image_paths,
        trashed_at: None,
        tagline: None,
        content_rating: None,
        locked_fields: vec![],
        labels: vec![],
        item_prefs: serde_json::json!({}),
        date_added: now.clone(),
        updated_at: now,
    })?;

    let container = parser::container_from_path(video_path);
    let file_id = stable_id(&format!("file:{path_str}"));
    let (
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        streams,
    ) = build_streams_with_optional_probe(
        video_path,
        &container,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        probe,
    )
    .await;
    let runtime_ticks = duration_ms.map(|d| d * TICKS_PER_MS);
    if let Some(rt) = runtime_ticks {
        let _ = db.update_item_runtime_ticks(&item_id, rt);
    }
    db.upsert_media_file(&MediaFileRecord {
        id: file_id.clone(),
        item_id,
        path: path_str,
        size,
        mtime_ms,
        container,
        version_label: None,
        fingerprint,
        probe_status,
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        chapters_json,
        probed_at,
        last_seen_at: seen_at,
    })?;
    let sub_start = streams.iter().map(|s| s.stream_index).max().unwrap_or(-1) + 1;
    let subs = parser::discover_external_subtitles(video_path, sub_start);
    db.replace_streams_and_subs(&file_id, &streams, &subs)?;
    Ok(true)
}

