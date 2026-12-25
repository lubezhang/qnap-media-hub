use std::fs;
use std::io::Write;
use std::sync::Arc;

use axum::body::Body;
use encoding_rs::GB18030;
use futures_util::StreamExt;
use http::{header, Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use qnap_media_hub::api::AppState;
use qnap_media_hub::build_app;
use qnap_media_hub::config::{AppConfig, AppPaths};
use qnap_media_hub::db::{
    now_iso, Database, ExternalSubtitleRecord, MediaFileRecord, MediaItemRecord, MediaStreamRecord,
};

async fn collect_bytes(body: Body) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        out.extend_from_slice(&chunk);
    }
    out
}

async fn send_json(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = collect_bytes(resp.into_body()).await;
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!("非 JSON 响应 (status={status}): {}", String::from_utf8_lossy(&bytes))
        })
    };
    (status, val)
}

#[allow(clippy::too_many_arguments)]
fn make_item(
    id: &str,
    lib_id: &str,
    parent_id: Option<&str>,
    series_id: Option<&str>,
    item_type: &str,
    title: &str,
    season: Option<i32>,
    ep: Option<i32>,
) -> MediaItemRecord {
    let now = now_iso();
    MediaItemRecord {
        id: id.into(),
        library_id: lib_id.into(),
        parent_id: parent_id.map(str::to_string),
        series_id: series_id.map(str::to_string),
        item_type: item_type.into(),
        title: title.into(),
        original_title: Some("Attack on Titan".into()),
        sort_title: title.into(),
        year: Some(2013),
        overview: None,
        premiere_date: None,
        runtime_ticks: None,
        rating: None,
        season_number: season,
        episode_number: ep,
        tmdb_id: Some("1429".into()),
        imdb_id: Some("tt2560140".into()),
        plex_guid: None,
        metadata_locked: false,
        genres: vec!["动画".into()],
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

fn make_file(id: &str, item_id: &str, path: &std::path::Path) -> MediaFileRecord {
    MediaFileRecord {
        id: id.into(),
        item_id: item_id.into(),
        path: path.to_string_lossy().to_string(),
        size: 1024,
        mtime_ms: 0,
        container: "mkv".into(),
        version_label: None,
        fingerprint: format!("fp-{id}"),
        probe_status: "ok".into(),
        duration_ms: Some(1_400_000),
        bitrate: None,
        video_codec: Some("h264".into()),
        audio_codec: Some("aac".into()),
        width: Some(1920),
        height: Some(1080),
        chapters_json: "[]".into(),
        probed_at: None,
        last_seen_at: now_iso(),
    }
}

fn build_sub_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }
    cursor.into_inner()
}

#[tokio::test]
async fn subtitle_summary_zip_pack_and_batch_skip_e2e() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let media_root = tmp.path().join("media").join("Anime");
    let s1_dir = media_root.join("Attack.on.Titan").join("Season 01");
    let s2_dir = media_root.join("Attack.on.Titan").join("Season 02");
    fs::create_dir_all(&s1_dir).unwrap();
    fs::create_dir_all(&s2_dir).unwrap();

    let paths = Arc::new(AppPaths::from_data_dir(&data_dir));
    paths.ensure_dirs().unwrap();
    let cfg = Arc::new(AppConfig::default());
    let db = Database::open(&paths.db_path).unwrap();
    {
        let mut s = db.get_settings().unwrap_or_default();
        s.plex_metadata_enabled = false;
        s.enable_public_fallback = false;
        db.save_settings(&s).unwrap();
    }

    let user = db.create_user("sub_admin", "pass1234", true).unwrap();
    let token = db
        .create_token(&user.id, Some("dev-1"), Some("test"), Some("cli"))
        .unwrap();

    let lib = db
        .create_library(
            "动漫",
            "tvshows",
            &[media_root.to_string_lossy().to_string()],
            false,
        )
        .unwrap();

    let series = make_item("series-1", &lib.id, None, None, "Series", "进击的巨人", None, None);
    let s1 = make_item("season-1", &lib.id, Some("series-1"), Some("series-1"), "Season", "第 1 季", Some(1), None);
    let s2 = make_item("season-2", &lib.id, Some("series-1"), Some("series-1"), "Season", "第 2 季", Some(2), None);
    let ep1 = make_item("ep-1", &lib.id, Some("season-1"), Some("series-1"), "Episode", "致两千年后的你", Some(1), Some(1));
    let ep2 = make_item("ep-2", &lib.id, Some("season-1"), Some("series-1"), "Episode", "那一天", Some(1), Some(2));
    let ep3 = make_item("ep-3", &lib.id, Some("season-2"), Some("series-1"), "Episode", "兽之巨人", Some(2), Some(1));

    for it in [&series, &s1, &s2, &ep1, &ep2, &ep3] {
        db.upsert_media_item(it).unwrap();
    }

    let f1_path = s1_dir.join("AOT.S01E01.mkv");
    let f2_path = s1_dir.join("AOT.S01E02.mkv");
    let f3_path = s2_dir.join("AOT.S02E01.mkv");
    fs::write(&f1_path, b"mock1").unwrap();
    fs::write(&f2_path, b"mock2").unwrap();
    fs::write(&f3_path, b"mock3").unwrap();

    let f1 = make_file("f-1", "ep-1", &f1_path);
    let f2 = make_file("f-2", "ep-2", &f2_path);
    let f3 = make_file("f-3", "ep-3", &f3_path);
    db.upsert_media_file(&f1).unwrap();
    db.upsert_media_file(&f2).unwrap();
    db.upsert_media_file(&f3).unwrap();

    // ep-1 已有内封中文字幕
    db.replace_streams_and_subs(
        &f1.id,
        &[MediaStreamRecord {
            stream_index: 2,
            stream_type: "Subtitle".into(),
            codec: Some("ass".into()),
            language: Some("chi".into()),
            title: Some("简日双语".into()),
            width: None,
            height: None,
            bit_depth: None,
            video_range: None,
            channels: None,
            is_default: true,
            is_forced: false,
            is_external: false,
            profile: None,
            color_transfer: None,
            color_primaries: None,
            channel_layout: None,
            codec_long_name: None,
        }],
        &[],
    )
    .unwrap();

    // ep-2 已有外挂中文字幕
    let ex_sub_path = s1_dir.join("AOT.S01E02.zh-CN.srt");
    fs::write(&ex_sub_path, "1\n00:00:01,000 --> 00:00:02,000\n已有字幕\n").unwrap();
    db.insert_external_subtitle(
        &f2.id,
        &ExternalSubtitleRecord {
            sub_index: 100,
            path: ex_sub_path.to_string_lossy().to_string(),
            format: "srt".into(),
            language: Some("zh-CN".into()),
            title: Some("已有中文".into()),
            is_forced: false,
            is_default: true,
            size: 50,
            mtime_ms: 0,
        },
    )
    .unwrap();

    let state = AppState::new(cfg, paths.clone(), db.clone());
    let app = build_app(state);

    // 1. 验证字幕覆盖统计 summary 接口
    let (st, summary) = send_json(
        &app,
        Request::builder()
            .uri("/api/admin/media/series-1/subtitles/summary")
            .header("X-Emby-Token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], 3);
    assert_eq!(summary["has_embedded_zh"], 1);
    assert_eq!(summary["has_external_zh"], 1);
    assert_eq!(summary["missing_zh"], 1);
    assert_eq!(summary["is_anime_hint"], true);

    // 2. 上传包含 GB18030 .ass 与 UTF-8 .srt 的 ZIP 字幕包，验证 preview 智能匹配
    let ass_utf8 = "[Script Info]\nTitle: 兽之巨人\n[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,你好，巨人！\n";
    let (ass_gbk, _, _) = GB18030.encode(ass_utf8);
    let zip_bytes = build_sub_zip(&[
        ("Season 2/AOT.S02E01.chs.ass", ass_gbk.as_ref()),
        ("Season 1/AOT.S01E01.chs.srt", "1\n00:00:01,000 --> 00:00:02,000\n第一集\n".as_bytes()),
    ]);

    let (st, preview) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/media/series-1/subtitles/pack/preview?filename=aot_subs.zip&language=zh-CN&prefer_ass=1")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(zip_bytes))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview["entry_count"], 2);
    assert_eq!(preview["matched_count"], 2);
    let pack_id = preview["pack_id"].as_str().unwrap().to_string();

    // 确认暂存文件位于 ${DATA_DIR}/tmp/subpacks/
    assert!(paths.tmp_dir.join("subpacks").join(format!("{pack_id}.zip")).is_file());

    // 3. Apply 关联（skip_existing_zh=true：仅 ep-3 会真正落盘，ep-1 跳过）
    let mut mappings = Vec::new();
    for s in preview["suggestions"].as_array().unwrap() {
        if let Some(idx) = s["matched_entry_index"].as_u64() {
            mappings.push(json!({
                "file_id": s["file_id"],
                "entry_index": idx,
            }));
        }
    }
    let (st, apply_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/media/series-1/subtitles/pack/apply")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "pack_id": pack_id,
                    "language": "zh-CN",
                    "set_default": true,
                    "skip_existing_zh": true,
                    "overwrite_existing": false,
                    "mappings": mappings,
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(apply_res["applied"], 1);
    assert_eq!(apply_res["skipped"], 1);
    assert_eq!(apply_res["failed"], 0);

    // 临时包已清理
    assert!(!paths.tmp_dir.join("subpacks").join(format!("{pack_id}.zip")).exists());

    // 验证 ep-3 磁盘文件为 UTF-8 且入库成功
    let ep3_subs = db.list_subtitles_for_file(&f3.id).unwrap();
    assert_eq!(ep3_subs.len(), 1);
    assert_eq!(ep3_subs[0].format, "ass");
    assert_eq!(ep3_subs[0].language.as_deref(), Some("zh-CN"));
    let saved_content = fs::read_to_string(&ep3_subs[0].path).unwrap();
    assert!(saved_content.contains("你好，巨人！"));

    // 验证 Jellyfin PlaybackInfo 和 Plex 详情都能立即可见新字幕
    let (st, pb) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri(format!("/Items/ep-3/PlaybackInfo?api_key={token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let streams = pb["MediaSources"][0]["MediaStreams"].as_array().unwrap();
    assert!(streams.iter().any(|s| s["Type"] == "Subtitle" && s["IsExternal"] == true));

    let (st, plex_meta) = send_json(
        &app,
        Request::builder()
            .uri(format!("/library/metadata/ep-3?X-Plex-Token={token}"))
            .header(header::ACCEPT, "application/json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let parts = plex_meta["MediaContainer"]["Video"][0]["Media"][0]["Part"][0]["Stream"]
        .as_array()
        .unwrap_or_else(|| panic!("Plex 响应缺少 Stream 数组: {plex_meta}"));
    assert!(parts.iter().any(|s| s["streamType"] == 3 && s["language"] == "zh-CN"));

    // 4. 此时全剧 3 集均已有中文字幕，启动批量下载应立即全部跳过并完成（不触发外网请求）
    let (st, started) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/media/series-1/subtitles/batch-download")
            .header("X-Emby-Token", &token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "language": "zh-CN",
                    "skip_existing_zh": true,
                    "prefer_ass": true,
                    "set_default": true,
                    "enable_pack_search": false,
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let job_id = started["job_id"].as_str().unwrap().to_string();

    let mut finished_job = Value::Null;
    for _ in 0..20 {
        let (st, j) = send_json(
            &app,
            Request::builder()
                .uri(format!("/api/admin/subtitles/jobs/{job_id}"))
                .header("X-Emby-Token", &token)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if j["status"] == "completed" {
            finished_job = j;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(finished_job["status"], "completed");
    assert_eq!(finished_job["total"], 3);
    assert_eq!(finished_job["skipped"], 3);
    assert_eq!(finished_job["downloaded"], 0);
}
