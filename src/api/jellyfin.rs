use std::collections::HashMap;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{json_error, require_user, AppState, JELLYFIN_COMPAT_VERSION};
use crate::auth::{self, acl};
use crate::db::{CollectionRecord, ItemQuery, LibraryRecord, MediaItemRecord, PlaylistRecord, UserRecord};

fn user_dto(user: &UserRecord, server_id: &str) -> Value {
    json!({
        "Name": user.username,
        "ServerId": server_id,
        "Id": user.id,
        "HasPassword": true,
        "HasConfiguredPassword": true,
        "EnableAutoLogin": false,
        "Policy": {
            "IsAdministrator": user.is_admin,
            "IsHidden": false,
            "IsDisabled": false,
            "EnableAllDevices": true,
            "EnableAllFolders": user.is_admin,
            "EnabledFolders": [],
            "BlockedTags": [],
            "EnableMediaPlayback": true,
            "EnableAudioPlaybackTranscoding": false,
            "EnableVideoPlaybackTranscoding": false,
            "EnablePlaybackRemuxing": false,
            "EnableContentDownloading": true,
            "EnableRemoteAccess": true
        }
    })
}

fn image_tags_for(item: &MediaItemRecord) -> Value {
    let mut map = serde_json::Map::new();
    let tag = item.updated_at.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect::<String>();
    if item.image_paths.primary.is_some() || item.image_paths.thumb.is_some() {
        map.insert("Primary".to_string(), json!(tag));
    }
    if item.image_paths.backdrop.is_some() {
        map.insert("Backdrop".to_string(), json!(tag));
    }
    if item.image_paths.logo.is_some() {
        map.insert("Logo".to_string(), json!(tag));
    }
    if item.image_paths.thumb.is_some() {
        map.insert("Thumb".to_string(), json!(tag));
    }
    Value::Object(map)
}

fn jellyfin_video_range_pair(raw: Option<&str>) -> (&'static str, &'static str) {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return ("Unknown", "Unknown");
    };
    match v.to_ascii_uppercase().as_str() {
        "SDR" => ("SDR", "SDR"),
        "HDR10" | "HDR" => ("HDR", "HDR10"),
        "HDR10PLUS" | "HDR10+" => ("HDR", "HDR10Plus"),
        "HLG" => ("HDR", "HLG"),
        "DOVI" | "DV" => ("HDR", "DOVI"),
        _ => ("Unknown", "Unknown"),
    }
}

fn jellyfin_subtitle_codec(format: &str) -> String {
    match format.trim().to_ascii_lowercase().as_str() {
        "srt" | "subrip" => "subrip".to_string(),
        "ass" => "ass".to_string(),
        "ssa" => "ssa".to_string(),
        "vtt" | "webvtt" => "vtt".to_string(),
        "sup" | "pgssub" => "pgssub".to_string(),
        "sub" | "dvdsub" => "dvdsub".to_string(),
        other => other.to_string(),
    }
}

fn jellyfin_iso639_2_lang(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let norm = trimmed.to_ascii_lowercase().replace('_', "-");
    let mapped = match norm.as_str() {
        "zh" | "zh-cn" | "zh-hans" | "zh-sg" | "zh-tw" | "zh-hk" | "zh-hant" | "chs" | "cht"
        | "sc" | "tc" | "chi" | "zho" => "zho",
        "en" | "en-us" | "en-gb" | "eng" => "eng",
        "ja" | "jp" | "ja-jp" | "jpn" => "jpn",
        "ko" | "kr" | "ko-kr" | "kor" => "kor",
        "fr" | "fr-fr" | "fra" | "fre" => "fra",
        "de" | "de-de" | "deu" | "ger" => "deu",
        "es" | "es-es" | "spa" => "spa",
        "ru" | "ru-ru" | "rus" => "rus",
        "it" | "it-it" | "ita" => "ita",
        "pt" | "pt-br" | "por" => "por",
        "th" | "th-th" | "tha" => "tha",
        "vi" | "vi-vn" | "vie" => "vie",
        "und" => "und",
        _ => return Some(trimmed.to_string()),
    };
    Some(mapped.to_string())
}

fn jellyfin_lang_display_label(raw: Option<&str>) -> Option<&'static str> {
    let s = raw?.trim().to_ascii_lowercase().replace('_', "-");
    if s.is_empty() {
        return None;
    }
    let label = match s.as_str() {
        "zh-cn" | "zh-hans" | "zh-sg" | "chs" | "sc" => "简体中文",
        "zh-tw" | "zh-hk" | "zh-hant" | "cht" | "tc" => "繁体中文",
        "zh" | "zho" | "chi" => "中文",
        "en" | "en-us" | "en-gb" | "eng" => "English",
        "ja" | "jp" | "ja-jp" | "jpn" => "日本語",
        "ko" | "kr" | "ko-kr" | "kor" => "한국어",
        "fr" | "fr-fr" | "fra" | "fre" => "Français",
        "de" | "de-de" | "deu" | "ger" => "Deutsch",
        "es" | "es-es" | "spa" => "Español",
        "ru" | "ru-ru" | "rus" => "Русский",
        "it" | "it-it" | "ita" => "Italiano",
        "pt" | "pt-br" | "por" => "Português",
        "th" | "th-th" | "tha" => "ไทย",
        "vi" | "vi-vn" | "vie" => "Tiếng Việt",
        _ => return None,
    };
    Some(label)
}

fn jellyfin_subtitle_display_title(sub: &crate::db::ExternalSubtitleRecord) -> String {
    let lang_label = jellyfin_lang_display_label(sub.language.as_deref());
    let title = sub.title.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match (title, lang_label) {
        (Some(t), Some(lbl)) => {
            let tl = t.to_ascii_lowercase();
            let has_lang_hint = t.contains("中文")
                || t.contains('简')
                || t.contains('繁')
                || t.contains("漢")
                || t.contains("日本")
                || t.contains("한국")
                || tl.contains("english")
                || tl.contains("chinese")
                || tl.contains("japanese")
                || tl.contains("korean")
                || tl.contains("français")
                || tl.contains("deutsch")
                || tl.contains("español");
            if has_lang_hint {
                t.to_string()
            } else {
                format!("{lbl} - {t}")
            }
        }
        (Some(t), None) => t.to_string(),
        (None, Some(lbl)) => lbl.to_string(),
        (None, None) => "Subtitle".to_string(),
    }
}

fn media_sources_from_ctx(item: &MediaItemRecord, ctx: &crate::db::MediaBatchContext) -> Vec<Value> {
    let files = ctx
        .files_by_item
        .get(&item.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut sources = Vec::new();
    for f in files {
        let mut media_streams = Vec::new();
        let mut default_audio_stream_index: Option<i32> = None;
        let mut first_audio_stream_index: Option<i32> = None;
        let mut default_embedded_sub_index: Option<i32> = None;
        let mut default_external_sub_index: Option<i32> = None;

        if let Some(streams) = ctx.streams_by_file.get(&f.id) {
            for s in streams {
                if s.stream_type == "Audio" {
                    if first_audio_stream_index.is_none() {
                        first_audio_stream_index = Some(s.stream_index);
                    }
                    if s.is_default && default_audio_stream_index.is_none() {
                        default_audio_stream_index = Some(s.stream_index);
                    }
                } else if s.stream_type == "Subtitle"
                    && s.is_default
                    && default_embedded_sub_index.is_none()
                {
                    default_embedded_sub_index = Some(s.stream_index);
                }
                let (video_range, video_range_type) = if s.stream_type == "Video" {
                    jellyfin_video_range_pair(s.video_range.as_deref())
                } else {
                    ("Unknown", "Unknown")
                };
                let is_text_sub = s.stream_type == "Subtitle"
                    && !matches!(
                        s.codec
                            .as_deref()
                            .map(|c| c.to_ascii_lowercase())
                            .as_deref(),
                        Some(
                            "pgssub"
                                | "hdmv_pgs_subtitle"
                                | "dvdsub"
                                | "dvd_subtitle"
                                | "sup"
                                | "sub"
                        )
                    );
                let mut stream_obj = json!({
                    "Index": s.stream_index,
                    "Type": s.stream_type,
                    "Codec": s.codec,
                    "CodecLongName": s.codec_long_name,
                    "Profile": s.profile,
                    "Language": jellyfin_iso639_2_lang(s.language.as_deref()),
                    "DisplayTitle": s.title.clone().or_else(|| {
                        if s.stream_type == "Video" {
                            match (s.height, s.codec.as_deref(), s.video_range.as_deref()) {
                                (Some(h), Some(c), Some(r)) => Some(format!("{h}p {c} {r}")),
                                (Some(h), Some(c), None) => Some(format!("{h}p {c}")),
                                _ => s.codec.clone(),
                            }
                        } else {
                            s.codec.clone()
                        }
                    }),
                    "Title": s.title,
                    "Width": s.width,
                    "Height": s.height,
                    "BitDepth": s.bit_depth,
                    "VideoRange": video_range,
                    "VideoRangeType": video_range_type,
                    "ColorTransfer": s.color_transfer,
                    "ColorPrimaries": s.color_primaries,
                    "Channels": s.channels,
                    "ChannelLayout": s.channel_layout,
                    "IsDefault": s.is_default,
                    "IsForced": s.is_forced,
                    "IsHearingImpaired": false,
                    "IsInterlaced": false,
                    "IsTextSubtitleStream": is_text_sub,
                    "SupportsExternalStream": false,
                    "IsExternal": s.is_external
                });
                if s.stream_type == "Subtitle" {
                    stream_obj["DeliveryMethod"] = json!("Embed");
                }
                media_streams.push(stream_obj);
            }
        }
        let mut etag_seed = format!("{}:{}", f.size, f.mtime_ms);
        if let Some(subs) = ctx.subtitles_by_file.get(&f.id) {
            for sub in subs {
                if sub.is_default && default_external_sub_index.is_none() {
                    default_external_sub_index = Some(sub.sub_index);
                }
                let fmt_lower = sub.format.to_ascii_lowercase();
                let delivery_url = format!(
                    "/Videos/{}/{}/Subtitles/{}/0/Stream.{}",
                    item.id, f.id, sub.sub_index, fmt_lower
                );
                let display_title = jellyfin_subtitle_display_title(sub);
                let title = sub
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&display_title);
                etag_seed.push_str(&format!("|s{}:{}:{}", sub.sub_index, sub.size, sub.mtime_ms));
                media_streams.push(json!({
                    "Index": sub.sub_index,
                    "Type": "Subtitle",
                    "Codec": jellyfin_subtitle_codec(&fmt_lower),
                    "Language": jellyfin_iso639_2_lang(sub.language.as_deref()),
                    "Title": title,
                    "DisplayTitle": display_title,
                    "IsDefault": sub.is_default,
                    "IsForced": sub.is_forced,
                    "IsHearingImpaired": false,
                    "IsInterlaced": false,
                    "IsExternal": true,
                    "IsExternalUrl": false,
                    "IsTextSubtitleStream": !matches!(fmt_lower.as_str(), "sup" | "sub" | "pgssub" | "dvdsub"),
                    "SupportsExternalStream": true,
                    "DeliveryMethod": "External",
                    "DeliveryUrl": delivery_url,
                    "VideoRange": "Unknown",
                    "VideoRangeType": "Unknown",
                    "LocalizedDefault": "Default",
                    "LocalizedExternal": "External",
                    "LocalizedForced": "Forced",
                    "LocalizedHearingImpaired": "Hearing Impaired",
                    "LocalizedUndefined": "Undefined",
                    "LocalizedLanguage": jellyfin_lang_display_label(sub.language.as_deref()),
                    "Path": sub.path
                }));
            }
        }

        let etag = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            etag_seed.hash(&mut h);
            format!("{:016x}", h.finish())
        };
        let default_audio_idx = default_audio_stream_index.or(first_audio_stream_index);
        let default_sub_idx = default_external_sub_index.or(default_embedded_sub_index);

        let name = f
            .version_label
            .clone()
            .unwrap_or_else(|| item.title.clone());
        let direct_url = format!(
            "/Videos/{}/stream?static=true&MediaSourceId={}",
            item.id, f.id
        );
        sources.push(json!({
            "Protocol": "File",
            "Id": f.id,
            "Path": f.path,
            "Type": "Default",
            "Container": f.container,
            "Size": f.size,
            "Bitrate": f.bitrate,
            "Name": name,
            "ETag": etag,
            "IsRemote": false,
            "RunTimeTicks": f.duration_ms.map(|d| d * 10_000).or(item.runtime_ticks),
            "SupportsTranscoding": false,
            "SupportsDirectStream": true,
            "SupportsDirectPlay": true,
            "SupportsProbing": true,
            "IgnoreDts": false,
            "IgnoreIndex": false,
            "GenPtsInput": false,
            "ReadAtNativeFramerate": false,
            "IsInfiniteStream": false,
            "RequiresOpening": false,
            "RequiresClosing": false,
            "RequiresLooping": false,
            "UseMostCompatibleTranscodingProfile": false,
            "HasSegments": false,
            "MediaAttachments": [],
            "DefaultAudioStreamIndex": default_audio_idx,
            "DefaultSubtitleStreamIndex": default_sub_idx,
            "DirectStreamUrl": direct_url,
            "MediaStreams": media_streams,
            "Formats": [],
            "RequiredHttpHeaders": {}
        }));
    }
    sources
}

fn media_sources_for(state: &AppState, item: &MediaItemRecord) -> Vec<Value> {
    let ctx = state
        .db
        .load_media_batch_context(
            "",
            std::slice::from_ref(item),
            crate::db::BatchLoadOpts {
                files_and_streams: true,
                subtitles: true,
                ..Default::default()
            },
        )
        .unwrap_or_default();
    media_sources_from_ctx(item, &ctx)
}

fn format_jellyfin_iso_date(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains('T') {
        Some(s.to_string())
    } else if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        Some(format!("{s}T00:00:00.0000000Z"))
    } else {
        Some(s.to_string())
    }
}

fn detect_local_address(headers: &HeaderMap, port: u16) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    if let Some(host) = headers
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("{proto}://{host}")
    } else {
        format!("http://127.0.0.1:{port}")
    }
}

fn normalize_item_type(raw: &str) -> Option<String> {
    crate::core::dict::normalize_jellyfin_item_type(raw)
}

fn item_dtos_batch(
    state: &AppState,
    user_id: &str,
    items: &[MediaItemRecord],
    include_detail: bool,
) -> Vec<Value> {
    if items.is_empty() {
        return Vec::new();
    }
    let ctx = state
        .db
        .load_media_batch_context(
            user_id,
            items,
            crate::db::BatchLoadOpts {
                files_and_streams: true,
                subtitles: true,
                parent_series_titles: true,
                ..Default::default()
            },
        )
        .unwrap_or_default();
    let series_ids: Vec<String> = items
        .iter()
        .filter(|i| i.item_type == "Episode")
        .filter_map(|i| i.series_id.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let series_map: std::collections::HashMap<String, (String, bool)> = if series_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        let refs: Vec<&str> = series_ids.iter().map(String::as_str).collect();
        state.db.batch_get_series_brief(&refs).unwrap_or_default()
    };
    items
        .iter()
        .map(|it| item_dto_with_ctx(state, it, include_detail, &ctx, &series_map))
        .collect()
}

fn item_dto(state: &AppState, user_id: &str, item: &MediaItemRecord, include_detail: bool) -> Value {
    item_dtos_batch(state, user_id, std::slice::from_ref(item), include_detail)
        .into_iter()
        .next()
        .unwrap_or(Value::Null)
}

fn item_dto_with_ctx(
    state: &AppState,
    item: &MediaItemRecord,
    include_detail: bool,
    ctx: &crate::db::MediaBatchContext,
    series_map: &std::collections::HashMap<String, (String, bool)>,
) -> Value {
    let ud = ctx.user_data.get(&item.id).cloned().unwrap_or_default();
    let pct = match (item.runtime_ticks, ud.position_ticks) {
        (Some(rt), pos) if rt > 0 && pos > 0 => ((pos as f64 / rt as f64) * 100.0).min(100.0),
        _ => 0.0,
    };

    let mut provider_ids = serde_json::Map::new();
    if let Some(tid) = &item.tmdb_id {
        provider_ids.insert("Tmdb".to_string(), json!(tid));
    }
    if let Some(iid) = &item.imdb_id {
        provider_ids.insert("Imdb".to_string(), json!(iid));
    }

    let is_folder = matches!(item.item_type.as_str(), "Series" | "Season" | "CollectionFolder");
    let media_type = match item.item_type.as_str() {
        "Movie" | "Episode" => Some("Video"),
        _ => None,
    };

    let mut obj = json!({
        "Name": item.title,
        "OriginalTitle": item.original_title,
        "ServerId": state.config.server_id,
        "Id": item.id,
        "ParentId": item.parent_id,
        "SeriesId": item.series_id,
        "SeasonId": if item.item_type == "Episode" { item.parent_id.clone() } else { None },
        "Type": item.item_type,
        "MediaType": media_type,
        "IsFolder": is_folder,
        "LocationType": "FileSystem",
        "IsPlaceHolder": false,
        "PlayAccess": "Full",
        "ProductionYear": item.year,
        "PremiereDate": format_jellyfin_iso_date(item.premiere_date.as_deref()),
        "DateCreated": format_jellyfin_iso_date(Some(&item.date_added)).unwrap_or_else(|| item.date_added.clone()),
        "RunTimeTicks": item.runtime_ticks,
        "CommunityRating": item.rating,
        "IndexNumber": if item.item_type == "Season" { item.season_number } else { item.episode_number },
        "ParentIndexNumber": if item.item_type == "Episode" { item.season_number } else { None },
        "Overview": item.overview,
        "Genres": item.genres,
        "ProviderIds": provider_ids,
        "ImageTags": image_tags_for(item),
        "BackdropImageTags": if item.image_paths.backdrop.is_some() { json!(["backdrop"]) } else { json!([]) },
        "UserData": {
            "PlaybackPositionTicks": ud.position_ticks,
            "PlayedPercentage": pct,
            "PlayCount": ud.play_count,
            "IsFavorite": ud.is_favorite,
            "Played": ud.played,
            "LastPlayedDate": ud.last_played_at,
            "Key": item.id
        }
    });

    if item.item_type == "Episode" {
        if let Some(sid) = &item.series_id {
            if let Some((title, has_primary)) = series_map.get(sid) {
                obj["SeriesName"] = json!(title);
                if *has_primary {
                    obj["SeriesPrimaryImageTag"] = json!("primary");
                }
            } else if let Some(title) = ctx.titles_by_id.get(sid) {
                obj["SeriesName"] = json!(title);
            }
        }
        if let Some(sn) = item.season_number {
            obj["SeasonName"] = json!(crate::db::format_season_title(sn));
        }
    }

    if matches!(item.item_type.as_str(), "Movie" | "Episode") {
        obj["VideoType"] = json!("VideoFile");
        // 无论客户端是否显式传 Fields=MediaSources，均附带直连媒体源，确保 Infuse 始终可识别视频文件
        let sources = media_sources_from_ctx(item, ctx);
        let has_subtitles = sources.iter().any(|src| {
            src.get("MediaStreams")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| arr.iter().any(|s| s.get("Type") == Some(&json!("Subtitle"))))
        });
        obj["HasSubtitles"] = json!(has_subtitles);
        obj["MediaSourceCount"] = json!(sources.len());
        obj["EnableMediaSourceDisplay"] = json!(true);
        if let Some(first) = sources.first() {
            if let Some(p) = first.get("Path") {
                obj["Path"] = p.clone();
            }
            if let Some(c) = first.get("Container") {
                obj["Container"] = c.clone();
            }
            if let Some(ms) = first.get("MediaStreams") {
                obj["MediaStreams"] = ms.clone();
            } else {
                obj["MediaStreams"] = json!([]);
            }
            if let Some(etag) = first.get("ETag") {
                obj["Etag"] = etag.clone();
            }
        } else {
            obj["MediaStreams"] = json!([]);
            let tag = item
                .updated_at
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(12)
                .collect::<String>();
            obj["Etag"] = json!(tag);
        }
        obj["MediaSources"] = json!(sources);
    }

    if include_detail {
        let people: Vec<Value> = item
            .people
            .iter()
            .map(|p| {
                let mut po = json!({
                    "Name": p.name,
                    "Role": p.role,
                    "Type": p.person_type,
                    "Id": crate::db::canonical_person_id(&p.name),
                });
                if let Some(filename) = p
                    .thumb
                    .as_deref()
                    .and_then(|t| t.strip_prefix("/Images/People/"))
                {
                    let stem = filename
                        .rsplit_once('.')
                        .map(|(s, _)| s)
                        .unwrap_or(filename);
                    if !stem.is_empty() {
                        po["PrimaryImageTag"] = json!(stem);
                    }
                }
                po
            })
            .collect();
        let studios: Vec<Value> = item
            .studios
            .iter()
            .map(|s| {
                json!({
                    "Name": s,
                    "Id": crate::db::canonical_studio_id(s),
                })
            })
            .collect();
        obj["People"] = json!(people);
        obj["Studios"] = json!(studios);
    }
    obj
}

fn library_view_dto(state: &AppState, lib: &LibraryRecord) -> Value {
    json!({
        "Name": lib.name,
        "ServerId": state.config.server_id,
        "Id": lib.id,
        "Etag": lib.id,
        "DateCreated": lib.created_at,
        "CanDelete": false,
        "CanDownload": false,
        "SortName": lib.name,
        "IsFolder": true,
        "Type": "CollectionFolder",
        "CollectionType": lib.collection_type,
        "LocationType": "FileSystem",
        "PlayAccess": "Full",
        "ImageTags": {},
        "BackdropImageTags": []
    })
}

fn collection_dto(state: &AppState, col: &CollectionRecord) -> Value {
    let mut img_tags = serde_json::Map::new();
    if col.poster_path.is_some() {
        img_tags.insert("Primary".to_string(), json!("col"));
    }
    json!({
        "Name": col.name,
        "ServerId": state.config.server_id,
        "Id": col.id,
        "ParentId": col.library_id,
        "Type": "BoxSet",
        "IsFolder": true,
        "Overview": col.overview,
        "ChildCount": col.item_count,
        "DateCreated": col.created_at,
        "ImageTags": img_tags,
        "BackdropImageTags": []
    })
}

fn playlist_dto(state: &AppState, pl: &PlaylistRecord) -> Value {
    json!({
        "Name": pl.name,
        "ServerId": state.config.server_id,
        "Id": pl.id,
        "Type": "Playlist",
        "IsFolder": true,
        "MediaType": "Video",
        "Overview": pl.summary,
        "ChildCount": pl.item_count,
        "DateCreated": pl.created_at,
        "ImageTags": {},
        "BackdropImageTags": []
    })
}

// ---------- System ----------

pub async fn system_info_public(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    Json(json!({
        "LocalAddress": detect_local_address(&headers, state.config.port),
        "ServerName": state.effective_server_name(),
        "Version": JELLYFIN_COMPAT_VERSION,
        "ProductName": "Jellyfin Server",
        "OperatingSystem": "Linux",
        "Id": state.config.server_id,
        "StartupWizardCompleted": !state.pairing.needs_setup(&state.db)
    }))
}

pub async fn system_info(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = require_user(&state, &headers, &query) {
        return resp;
    }
    Json(json!({
        "LocalAddress": detect_local_address(&headers, state.config.port),
        "ServerName": state.effective_server_name(),
        "Version": JELLYFIN_COMPAT_VERSION,
        "ProductName": "Jellyfin Server",
        "OperatingSystem": "Linux",
        "Id": state.config.server_id,
        "StartupWizardCompleted": !state.pairing.needs_setup(&state.db),
        "SupportsLibraryMonitor": false,
        "CanSelfRestart": false,
        "HasUpdateAvailable": false
    }))
    .into_response()
}

pub async fn get_system_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = require_user(&state, &headers, &query) {
        return resp;
    }
    Json(json!({ "IsLocal": true, "IsInNetwork": true })).into_response()
}

pub async fn get_root_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = require_user(&state, &headers, &query) {
        return resp;
    }
    Json(json!({
        "Id": "root",
        "Name": "Media Folders",
        "ServerId": state.config.server_id,
        "Type": "AggregateFolder",
        "IsFolder": true,
        "LocationType": "Virtual",
        "PlayAccess": "Full",
        "ImageTags": {},
        "BackdropImageTags": []
    }))
    .into_response()
}

pub async fn system_ping(State(state): State<AppState>) -> impl IntoResponse {
    (StatusCode::OK, state.effective_server_name())
}

// ---------- Auth & Users ----------

#[derive(Deserialize)]
pub struct AuthByNameReq {
    #[serde(alias = "username")]
    #[serde(rename = "Username")]
    pub username: String,
    #[serde(alias = "pw", alias = "password")]
    #[serde(rename = "Pw")]
    pub pw: String,
}

pub async fn authenticate_by_name(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(req): Json<AuthByNameReq>,
) -> Response {
    if state.pairing.needs_setup(&state.db) {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "系统尚未初始化管理员账号，请先在 Web 管理控制台输入配对码设置管理员密码",
        );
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
    if !auth::verify_password(&req.pw, &user.password_hash) {
        state.login_limiter.record_failure(uname);
        return json_error(StatusCode::UNAUTHORIZED, "用户名或密码错误");
    }
    state.login_limiter.reset(uname);
    let client_info = auth::extract_client_auth(&headers, &query);
    let token = match state.db.create_token(
        &user.id,
        client_info.device_id.as_deref(),
        client_info.device.as_deref(),
        client_info.client.as_deref(),
    ) {
        Ok(t) => t,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };

    Json(json!({
        "User": user_dto(&user, &state.config.server_id),
        "AccessToken": token,
        "ServerId": state.config.server_id,
        "SessionInfo": {
            "UserId": user.id,
            "UserName": user.username,
            "Client": client_info.client.unwrap_or_else(|| "Infuse".to_string()),
            "DeviceName": client_info.device.unwrap_or_else(|| "Apple Device".to_string()),
            "DeviceId": client_info.device_id.unwrap_or_default(),
            "SupportsRemoteControl": false
        }
    }))
    .into_response()
}

pub async fn users_public(State(state): State<AppState>) -> Response {
    let users = state.db.list_users().unwrap_or_default();
    let list: Vec<Value> = users
        .iter()
        .map(|u| user_dto(u, &state.config.server_id))
        .collect();
    Json(list).into_response()
}

pub async fn get_user_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    Json(user_dto(&user, &state.config.server_id)).into_response()
}

pub async fn get_user_by_id(
    State(state): State<AppState>,
    AxumPath(user_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let authed = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !authed.is_admin && authed.id != user_id {
        return json_error(StatusCode::FORBIDDEN, "无权访问其他用户信息");
    }
    let target = state
        .db
        .get_user_by_id(&user_id)
        .ok()
        .flatten()
        .unwrap_or(authed);
    Json(user_dto(&target, &state.config.server_id)).into_response()
}

// ---------- Views & Counts ----------

pub async fn get_user_views(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let items: Vec<Value> = libs.iter().map(|l| library_view_dto(&state, l)).collect();
    let total = items.len();
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

pub async fn get_item_counts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let c = state
        .db
        .get_counts_for_libs(allowed.as_deref())
        .unwrap_or_default();
    Json(json!({
        "MovieCount": c.movies,
        "SeriesCount": c.series,
        "EpisodeCount": c.episodes
    }))
    .into_response()
}

pub async fn get_genres(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let genres = state
        .db
        .list_genres_for_libs(allowed.as_deref())
        .unwrap_or_default();
    let items: Vec<Value> = genres
        .iter()
        .map(|g| {
            json!({
                "Name": g,
                "Id": crate::db::stable_id(&format!("genre:{g}")),
                "Type": "Genre"
            })
        })
        .collect();
    let total = items.len();
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

// ---------- Items ----------

fn build_item_query(query: &HashMap<String, String>) -> ItemQuery {
    let get = |keys: &[&str]| -> Option<String> {
        for k in keys {
            if let Some(v) = query.get(*k) {
                let t = v.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
        None
    };

    let mut item_types: Vec<String> = Vec::new();
    if let Some(s) = get(&["IncludeItemTypes", "includeItemTypes"]) {
        for raw in s.split(',') {
            if let Some(norm) = normalize_item_type(raw) {
                if !item_types.contains(&norm) {
                    item_types.push(norm);
                }
            }
        }
    }

    let ids: Vec<String> = get(&["Ids", "ids"])
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let person_ids: Vec<String> = get(&["PersonIds", "personIds"])
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let genre = get(&["Genres", "genres", "Genre", "genre"])
        .and_then(|s| s.split('|').next().map(|x| x.trim().to_string()))
        .filter(|s| !s.is_empty());
    let studio = get(&["Studios", "studios", "Studio", "studio"])
        .and_then(|s| s.split('|').next().map(|x| x.trim().to_string()))
        .filter(|s| !s.is_empty());

    let filters = get(&["Filters", "filters"]).unwrap_or_default().to_ascii_lowercase();
    let sort_order = get(&["SortOrder", "sortOrder"]).unwrap_or_default();
    let sort_desc = sort_order.eq_ignore_ascii_case("descending");

    ItemQuery {
        parent_id: get(&["ParentId", "parentId"]),
        series_id: get(&["SeriesId", "seriesId"]),
        item_types,
        ids,
        search_term: get(&["SearchTerm", "searchTerm"]),
        person: get(&["Person", "person"]),
        person_ids,
        genre,
        studio,
        recursive: get(&["Recursive", "recursive"])
            .map(|v| v.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
        sort_by: get(&["SortBy", "sortBy"]),
        sort_desc,
        only_unplayed: filters.contains("isunplayed"),
        only_played: filters.contains("isplayed") && !filters.contains("isunplayed"),
        only_favorite: filters.contains("isfavorite"),
        start_index: get(&["StartIndex", "startIndex"])
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0),
        limit: get(&["Limit", "limit"])
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(100),
        ..Default::default()
    }
}

pub async fn get_items(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let mut q = build_item_query(&query);
    q.allowed_library_ids = allowed.clone();

    let is_root_request = q
        .parent_id
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("root"))
        || (q.parent_id.is_none()
            && !q.recursive
            && q.item_types.is_empty()
            && q.ids.is_empty()
            && q.search_term.is_none()
            && !q.only_played
            && !q.only_unplayed
            && !q.only_favorite);
    if is_root_request && !q.recursive {
        let libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
        let dtos: Vec<Value> = libs.iter().map(|l| library_view_dto(&state, l)).collect();
        let total = dtos.len();
        return Json(json!({ "Items": dtos, "TotalRecordCount": total, "StartIndex": 0 }))
            .into_response();
    }
    if q.parent_id
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("root"))
    {
        q.parent_id = None;
    }

    // BoxSet 合集查询
    if q.item_types.len() == 1 && q.item_types[0].eq_ignore_ascii_case("BoxSet") {
        let cols = state
            .db
            .list_collections(q.parent_id.as_deref(), allowed.as_deref())
            .unwrap_or_default();
        let total = cols.len();
        let dtos: Vec<Value> = cols.iter().map(|c| collection_dto(&state, c)).collect();
        return Json(json!({ "Items": dtos, "TotalRecordCount": total, "StartIndex": 0 }))
            .into_response();
    }
    // Playlist 播放列表查询
    if q.item_types.len() == 1 && q.item_types[0].eq_ignore_ascii_case("Playlist") {
        let pls = state
            .db
            .list_playlists_for_user(&user.id, user.is_admin)
            .unwrap_or_default();
        let total = pls.len();
        let dtos: Vec<Value> = pls.iter().map(|p| playlist_dto(&state, p)).collect();
        return Json(json!({ "Items": dtos, "TotalRecordCount": total, "StartIndex": 0 }))
            .into_response();
    }

    // 若 ParentId 指向媒体库 ID，直接走 library_id 索引查询，消除跨列 OR
    if let Some(pid) = q.parent_id.clone() {
        if state.db.is_library_id(&pid) {
            q.library_id = Some(pid);
            q.parent_id = None;
        } else if let Ok(Some(col)) = state.db.get_collection(&pid) {
            if let Some(lib_id) = col.library_id.as_deref() {
                if !acl::can_access_library(&state.db, &user, lib_id).unwrap_or(false) {
                    return json_error(StatusCode::FORBIDDEN, "无权访问该合集");
                }
            }
            let items = state
                .db
                .list_collection_items(&pid, allowed.as_deref())
                .unwrap_or_default();
            let total = items.len();
            let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, true);
            return Json(json!({ "Items": dtos, "TotalRecordCount": total, "StartIndex": 0 }))
                .into_response();
        }
    }

    let include_detail = query
        .get("Fields")
        .or_else(|| query.get("fields"))
        .map(|f| {
            let fl = f.to_ascii_lowercase();
            fl.contains("mediasources") || fl.contains("overview") || fl.contains("people")
        })
        .unwrap_or(false);

    match state.db.query_items(&user.id, &q) {
        Ok((items, total)) => {
            let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, include_detail);
            Json(json!({
                "Items": dtos,
                "TotalRecordCount": total,
                "StartIndex": q.start_index
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_user_items(
    state: State<AppState>,
    AxumPath(_user_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_items(state, headers, query).await
}

pub async fn get_item_detail_by_id(
    state: State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_item_detail(state, AxumPath((String::new(), item_id)), headers, query).await
}

pub async fn get_item_detail(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if item_id.starts_with("person_") {
        let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
        if let Ok(Some(p)) = state.db.get_person_by_id_or_name(&item_id, allowed.as_deref()) {
            return Json(person_dto(&state, &p)).into_response();
        }
        return json_error(StatusCode::NOT_FOUND, "未找到该演职员");
    }
    if item_id.starts_with("extra_") {
        if let Ok(Some(ex)) = state.db.get_media_extra(&item_id) {
            if !acl::can_access_library(&state.db, &user, &ex.library_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权访问该花絮");
            }
            return Json(extra_dto(&state, &ex)).into_response();
        }
        return json_error(StatusCode::NOT_FOUND, "未找到该花絮");
    }
    // 优先查 media_items（命中率 99%+），未命中再兜底 library / collection / playlist
    match state.db.get_media_item(&item_id) {
        Ok(Some(item)) => {
            if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
            }
            return Json(item_dto(&state, &user.id, &item, true)).into_response();
        }
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
        Ok(None) => {}
    }
    if let Ok(Some(lib)) = state.db.get_library(&item_id) {
        if !acl::can_access_library(&state.db, &user, &lib.id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该媒体库");
        }
        return Json(library_view_dto(&state, &lib)).into_response();
    }
    if let Ok(Some(col)) = state.db.get_collection(&item_id) {
        if let Some(lib_id) = col.library_id.as_deref() {
            if !acl::can_access_library(&state.db, &user, lib_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权访问该合集");
            }
        }
        return Json(collection_dto(&state, &col)).into_response();
    }
    if let Ok(Some(pl)) = state.db.get_playlist(&item_id) {
        if !acl::can_access_playlist(&user, &pl) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该播放列表");
        }
        return Json(playlist_dto(&state, &pl)).into_response();
    }
    json_error(StatusCode::NOT_FOUND, "未找到该媒体条目")
}

pub async fn get_latest_items(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let parent_id = query.get("ParentId").or_else(|| query.get("parentId")).map(|s| s.as_str());
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20);
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let items = state
        .db
        .get_latest_items_for_libs(parent_id, allowed.as_deref(), limit)
        .unwrap_or_default();
    let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, true);
    Json(dtos).into_response()
}

pub async fn get_resume_items(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20);
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let (items, total) = state
        .db
        .get_resume_items_for_libs(&user.id, allowed.as_deref(), limit)
        .unwrap_or_default();
    let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, true);
    Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

// ---------- Shows ----------

pub async fn get_seasons(
    State(state): State<AppState>,
    AxumPath(series_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &series_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该剧集");
    }
    let q = ItemQuery {
        series_id: Some(series_id),
        allowed_library_ids: acl::visible_library_ids(&state.db, &user).unwrap_or(None),
        item_types: vec!["Season".to_string()],
        sort_by: Some("IndexNumber".to_string()),
        limit: 100,
        ..Default::default()
    };
    let (items, total) = state.db.query_items(&user.id, &q).unwrap_or_default();
    let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, false);
    Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

pub async fn get_episodes(
    State(state): State<AppState>,
    AxumPath(series_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &series_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该剧集");
    }
    let season_id = query.get("SeasonId").or_else(|| query.get("seasonId")).cloned();
    let season_num = query
        .get("Season")
        .or_else(|| query.get("season"))
        .and_then(|s| s.parse::<i32>().ok());
    let q = ItemQuery {
        series_id: Some(series_id),
        allowed_library_ids: acl::visible_library_ids(&state.db, &user).unwrap_or(None),
        parent_id: season_id,
        item_types: vec!["Episode".to_string()],
        sort_by: Some("IndexNumber".to_string()),
        limit: 500,
        ..Default::default()
    };
    let (mut items, _) = state.db.query_items(&user.id, &q).unwrap_or_default();
    if let Some(sn) = season_num {
        items.retain(|i| i.season_number == Some(sn));
    }
    let total = items.len();
    let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, true);
    Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

pub async fn get_next_up(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let series_id = query.get("SeriesId").or_else(|| query.get("seriesId")).map(|s| s.as_str());
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20);
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let items = state
        .db
        .get_next_up_items_for_libs(&user.id, series_id, allowed.as_deref(), limit)
        .unwrap_or_default();
    let total = items.len();
    let dtos: Vec<Value> = item_dtos_batch(&state, &user.id, &items, true);
    Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

// ---------- PlaybackInfo ----------

#[derive(Deserialize, Default)]
struct PlaybackInfoDto {
    #[serde(rename = "MediaSourceId", alias = "mediaSourceId")]
    media_source_id: Option<String>,
    #[serde(rename = "AudioStreamIndex", alias = "audioStreamIndex")]
    audio_stream_index: Option<i32>,
    #[serde(rename = "SubtitleStreamIndex", alias = "subtitleStreamIndex")]
    subtitle_stream_index: Option<i32>,
}

pub async fn get_playback_info_for_user(
    state: State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    get_playback_info(state, AxumPath(item_id), headers, query, body).await
}

pub async fn get_playback_info(
    State(state): State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if item_id.starts_with("extra_") {
        let Some(ex) = state.db.get_media_extra(&item_id).ok().flatten() else {
            return json_error(StatusCode::NOT_FOUND, "未找到花絮条目");
        };
        if !acl::can_access_library(&state.db, &user, &ex.library_id).unwrap_or(false) {
            return json_error(StatusCode::FORBIDDEN, "无权访问该花絮");
        }
        let src = json!({
            "Protocol": "File",
            "Id": ex.id,
            "Path": ex.path,
            "Type": "Default",
            "Container": ex.container,
            "Size": ex.size,
            "Name": ex.title,
            "IsRemote": false,
            "SupportsDirectPlay": true,
            "SupportsDirectStream": true,
            "SupportsTranscoding": false,
            "DirectStreamUrl": format!("/Videos/{}/stream?static=true", ex.id),
            "MediaStreams": [],
            "RequiredHttpHeaders": {}
        });
        return Json(json!({
            "MediaSources": [src],
            "PlaySessionId": format!("extra-{}", ex.id)
        }))
        .into_response();
    }
    let Some(item) = state.db.get_media_item(&item_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "未找到媒体条目");
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let dto: PlaybackInfoDto = if body.is_empty() {
        PlaybackInfoDto::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let mut sources = media_sources_for(&state, &item);
    let preferred_ms_id = query
        .get("MediaSourceId")
        .or_else(|| query.get("mediaSourceId"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            dto.media_source_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    if let Some(preferred_id) = preferred_ms_id.as_deref() {
        if let Some(pos) = sources
            .iter()
            .position(|s| s.get("Id").and_then(|v| v.as_str()) == Some(preferred_id))
        {
            if pos > 0 {
                let picked = sources.remove(pos);
                sources.insert(0, picked);
            }
        }
    }

    let requested_audio_idx = query
        .get("AudioStreamIndex")
        .or_else(|| query.get("audioStreamIndex"))
        .and_then(|s| s.trim().parse::<i32>().ok())
        .or(dto.audio_stream_index);
    let requested_sub_idx = query
        .get("SubtitleStreamIndex")
        .or_else(|| query.get("subtitleStreamIndex"))
        .and_then(|s| s.trim().parse::<i32>().ok())
        .or(dto.subtitle_stream_index);

    if let Some(first) = sources.first_mut() {
        if let Some(audio_idx) = requested_audio_idx {
            let exists = first
                .get("MediaStreams")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| {
                    arr.iter().any(|s| {
                        s.get("Type").and_then(|v| v.as_str()) == Some("Audio")
                            && s.get("Index").and_then(|v| v.as_i64()) == Some(audio_idx as i64)
                    })
                });
            if exists {
                first["DefaultAudioStreamIndex"] = json!(audio_idx);
            }
        }
        if let Some(sub_idx) = requested_sub_idx {
            if sub_idx == -1 {
                first["DefaultSubtitleStreamIndex"] = Value::Null;
            } else if sub_idx >= 0 {
                let exists = first
                    .get("MediaStreams")
                    .and_then(|v| v.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|s| {
                            s.get("Type").and_then(|v| v.as_str()) == Some("Subtitle")
                                && s.get("Index").and_then(|v| v.as_i64()) == Some(sub_idx as i64)
                        })
                    });
                if exists {
                    first["DefaultSubtitleStreamIndex"] = json!(sub_idx);
                }
            }
        }
    }

    let play_session_id = uuid::Uuid::new_v4().simple().to_string();
    Json(json!({
        "MediaSources": sources,
        "PlaySessionId": play_session_id
    }))
    .into_response()
}

// ---------- Sessions & UserData ----------

#[derive(Deserialize, Default)]
pub struct PlaybackReport {
    #[serde(rename = "ItemId", alias = "itemId")]
    pub item_id: Option<String>,
    #[serde(rename = "PositionTicks", alias = "positionTicks")]
    pub position_ticks: Option<i64>,
    #[serde(rename = "IsPaused", alias = "isPaused", default)]
    pub is_paused: bool,
}

pub async fn sessions_playing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<PlaybackReport>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let info = auth::extract_client_auth(&headers, &query);
    if let Some(Json(rep)) = body {
        if let Some(item_id) = rep.item_id {
            if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
            }
            let pos = rep.position_ticks.unwrap_or(0);
            let _ = state.db.set_playback_progress(&user.id, &item_id, pos, false);
            let play_state = if rep.is_paused { "paused" } else { "playing" };
            if let Ok(Some(item)) = state.db.get_media_item(&item_id) {
                state.sessions.report_playback(
                    &state.db,
                    &state.events,
                    &user.id,
                    &user.username,
                    &item.id,
                    &item.title,
                    &item.item_type,
                    info.client.as_deref(),
                    info.device.as_deref(),
                    "jellyfin",
                    play_state,
                    pos / 10_000,
                    item.runtime_ticks.unwrap_or(0) / 10_000,
                );
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn sessions_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<PlaybackReport>>,
) -> Response {
    sessions_playing(State(state), headers, Query(query), body).await
}

pub async fn sessions_stopped(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<PlaybackReport>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let info = auth::extract_client_auth(&headers, &query);
    if let Some(Json(rep)) = body {
        if let Some(item_id) = rep.item_id {
            if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
                return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
            }
            let pos = rep.position_ticks.unwrap_or(0);
            let mut mark_played = false;
            let threshold = state
                .db
                .get_settings()
                .map(|s| s.watched_threshold_percent.clamp(50, 99) as f64 / 100.0)
                .unwrap_or(0.90);
            if let Ok(Some(item)) = state.db.get_media_item(&item_id) {
                if let Some(rt) = item.runtime_ticks {
                    if rt > 0 && (pos as f64 / rt as f64) >= threshold {
                        mark_played = true;
                    }
                }
                if mark_played {
                    state.events.publish(crate::core::events::ServerEvent::PlaybackState {
                        session_key: format!("{}:{}:jellyfin", user.id, item.id),
                        user_id: user.id.clone(),
                        username: user.username.clone(),
                        item_id: item.id.clone(),
                        item_title: item.title.clone(),
                        state: "scrobble".to_string(),
                        transition: Some("scrobble".to_string()),
                        position_ms: pos / 10_000,
                        duration_ms: item.runtime_ticks.unwrap_or(0) / 10_000,
                        protocol: "jellyfin".to_string(),
                        client_name: info.client.clone(),
                    });
                }
                state.sessions.report_playback(
                    &state.db,
                    &state.events,
                    &user.id,
                    &user.username,
                    &item.id,
                    &item.title,
                    &item.item_type,
                    info.client.as_deref(),
                    info.device.as_deref(),
                    "jellyfin",
                    "stopped",
                    pos / 10_000,
                    item.runtime_ticks.unwrap_or(0) / 10_000,
                );
            }
            let _ = state.db.set_playback_progress(&user.id, &item_id, pos, mark_played);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn no_content_ok() -> impl IntoResponse {
    StatusCode::NO_CONTENT
}

pub async fn mark_played(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.set_played(&user.id, &item_id, true) {
        Ok(ud) => Json(json!({
            "PlaybackPositionTicks": ud.position_ticks,
            "PlayCount": ud.play_count,
            "IsFavorite": ud.is_favorite,
            "Played": ud.played,
            "LastPlayedDate": ud.last_played_at,
            "Key": ud.item_id
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn unmark_played(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.set_played(&user.id, &item_id, false) {
        Ok(ud) => Json(json!({
            "PlaybackPositionTicks": ud.position_ticks,
            "PlayCount": ud.play_count,
            "IsFavorite": ud.is_favorite,
            "Played": ud.played,
            "LastPlayedDate": ud.last_played_at,
            "Key": ud.item_id
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn mark_favorite(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.set_favorite(&user.id, &item_id, true) {
        Ok(ud) => Json(json!({
            "PlaybackPositionTicks": ud.position_ticks,
            "PlayCount": ud.play_count,
            "IsFavorite": ud.is_favorite,
            "Played": ud.played,
            "Key": ud.item_id
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn unmark_favorite(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !acl::can_access_item(&state.db, &user, &item_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权操作该条目");
    }
    match state.db.set_favorite(&user.id, &item_id, false) {
        Ok(ud) => Json(json!({
            "PlaybackPositionTicks": ud.position_ticks,
            "PlayCount": ud.play_count,
            "IsFavorite": ud.is_favorite,
            "Played": ud.played,
            "Key": ud.item_id
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

// ---------- Playlists ----------

#[derive(Deserialize, Default)]
pub struct CreatePlaylistReq {
    #[serde(rename = "Name", alias = "name")]
    pub name: String,
    #[serde(rename = "Ids", alias = "ids", default)]
    pub ids: Vec<String>,
}

pub async fn create_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Option<Json<CreatePlaylistReq>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let name = body
        .as_ref()
        .map(|b| b.name.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| query.get("Name").or_else(|| query.get("name")).cloned())
        .unwrap_or_default();
    if name.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "播放列表名称不能为空");
    }
    let pl = match state.db.create_playlist(&user.id, &name, None, "video", false) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let mut ids = body.map(|b| b.ids.clone()).unwrap_or_default();
    if ids.is_empty() {
        if let Some(q_ids) = query.get("Ids").or_else(|| query.get("ids")) {
            ids = q_ids
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    if !ids.is_empty() {
        let allowed_ids: Vec<String> = ids
            .into_iter()
            .filter(|iid| acl::can_access_item(&state.db, &user, iid).unwrap_or(false))
            .collect();
        if !allowed_ids.is_empty() {
            let _ = state.db.add_playlist_items(&pl.id, &allowed_ids);
        }
    }
    Json(json!({ "Id": pl.id })).into_response()
}

pub async fn get_playlist_items(
    State(state): State<AppState>,
    AxumPath(playlist_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&playlist_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_access_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该播放列表");
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let entries = state
        .db
        .list_playlist_items(&playlist_id, allowed.as_deref())
        .unwrap_or_default();
    let total = entries.len();
    let entry_items: Vec<MediaItemRecord> = entries.iter().map(|e| e.item.clone()).collect();
    let mut dtos = item_dtos_batch(&state, &user.id, &entry_items, true);
    for (dto, e) in dtos.iter_mut().zip(entries.iter()) {
        dto["PlaylistItemId"] = json!(e.item.id);
    }
    Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": 0
    }))
    .into_response()
}

pub async fn add_playlist_items(
    State(state): State<AppState>,
    AxumPath(playlist_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&playlist_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    let ids: Vec<String> = query
        .get("Ids")
        .or_else(|| query.get("ids"))
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !ids.is_empty() {
        let allowed_ids: Vec<String> = ids
            .into_iter()
            .filter(|iid| acl::can_access_item(&state.db, &user, iid).unwrap_or(false))
            .collect();
        if !allowed_ids.is_empty() {
            if let Err(e) = state.db.add_playlist_items(&playlist_id, &allowed_ids) {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn delete_playlist_items(
    State(state): State<AppState>,
    AxumPath(playlist_id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(pl) = state.db.get_playlist(&playlist_id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "播放列表不存在");
    };
    if !acl::can_modify_playlist(&user, &pl) {
        return json_error(StatusCode::FORBIDDEN, "无权修改该播放列表");
    }
    let ids: Vec<String> = query
        .get("EntryIds")
        .or_else(|| query.get("entryIds"))
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    for id in ids {
        let _ = state.db.remove_playlist_item(&playlist_id, &id);
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------- Infuse 握手与浏览兼容接口 ----------

pub async fn get_grouping_options(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let opts: Vec<Value> = libs
        .iter()
        .map(|l| json!({ "Name": l.name, "Id": l.id }))
        .collect();
    Json(opts).into_response()
}

pub async fn get_plugins(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    Json(json!([])).into_response()
}

pub async fn get_virtual_folders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let libs = acl::visible_libraries(&state.db, &user).unwrap_or_default();
    let folders: Vec<Value> = libs
        .iter()
        .map(|l| {
            json!({
                "Name": l.name,
                "ItemId": l.id,
                "CollectionType": l.collection_type,
                "Locations": l.paths
            })
        })
        .collect();
    Json(folders).into_response()
}

pub async fn get_display_preferences(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    Json(json!({
        "Id": id,
        "SortBy": "SortName",
        "SortOrder": "Ascending",
        "CustomPrefs": {}
    }))
    .into_response()
}

pub async fn get_items_filters(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let genres = state
        .db
        .list_genres_for_libs(allowed.as_deref())
        .unwrap_or_default();
    Json(json!({
        "Genres": genres,
        "Tags": [],
        "OfficialRatings": [],
        "Years": []
    }))
    .into_response()
}

pub async fn empty_array(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    Json(json!([])).into_response()
}

pub async fn empty_query_result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    Json(json!({
        "Items": [],
        "TotalRecordCount": 0,
        "StartIndex": 0
    }))
    .into_response()
}

pub async fn get_theme_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = require_user(&state, &headers, &query) {
        return r;
    }
    let empty = json!({ "Items": [], "TotalRecordCount": 0, "StartIndex": 0 });
    Json(json!({
        "ThemeVideosResult": empty,
        "ThemeSongsResult": empty,
        "SoundtrackSongsResult": empty
    }))
    .into_response()
}

fn person_dto(state: &AppState, p: &crate::db::PersonSummary) -> Value {
    let mut tags = json!({});
    if let Some(filename) = p
        .thumb
        .as_deref()
        .and_then(|t| t.strip_prefix("/Images/People/"))
    {
        let stem = filename
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(filename);
        if !stem.is_empty() {
            tags["Primary"] = json!(stem);
        }
    }
    json!({
        "Name": p.name,
        "ServerId": state.config.server_id,
        "Id": p.id,
        "Type": "Person",
        "PersonType": p.person_type,
        "ImageTags": tags,
        "BackdropImageTags": [],
        "ChildCount": p.item_count,
    })
}

fn extra_dto(state: &AppState, ex: &crate::db::MediaExtraRecord) -> Value {
    json!({
        "Name": ex.title,
        "ServerId": state.config.server_id,
        "Id": ex.id,
        "Type": if ex.extra_type == "Trailer" { "Trailer" } else { "Video" },
        "ExtraType": ex.extra_type,
        "MediaType": "Video",
        "IsFolder": false,
        "Container": ex.container,
        "Path": ex.path,
        "ParentId": ex.item_id,
        "ImageTags": {},
        "BackdropImageTags": [],
    })
}

pub async fn get_persons(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let lib_id = query
        .get("ParentId")
        .or_else(|| query.get("parentId"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("root"));
    let search_term = query
        .get("SearchTerm")
        .or_else(|| query.get("searchTerm"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let person_types: Vec<String> = query
        .get("PersonTypes")
        .or_else(|| query.get("personTypes"))
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let start_index = query
        .get("StartIndex")
        .or_else(|| query.get("startIndex"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100);
    match state.db.list_people_for_libs(
        allowed.as_deref(),
        lib_id,
        search_term,
        &person_types,
        start_index,
        limit,
    ) {
        Ok((people, total)) => {
            let items: Vec<Value> = people.iter().map(|p| person_dto(&state, p)).collect();
            Json(json!({
                "Items": items,
                "TotalRecordCount": total,
                "StartIndex": start_index,
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_person_by_name(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let decoded = urlencoding::decode(&name)
        .map(|s| s.into_owned())
        .unwrap_or(name);
    match state.db.get_person_by_id_or_name(&decoded, allowed.as_deref()) {
        Ok(Some(p)) => Json(person_dto(&state, &p)).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "未找到该演职员"),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_studios(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let lib_id = query
        .get("ParentId")
        .or_else(|| query.get("parentId"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("root"));
    let search_term = query
        .get("SearchTerm")
        .or_else(|| query.get("searchTerm"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let start_index = query
        .get("StartIndex")
        .or_else(|| query.get("startIndex"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100);
    match state
        .db
        .list_studios_for_libs(allowed.as_deref(), lib_id, search_term, start_index, limit)
    {
        Ok((studios, total)) => {
            let items: Vec<Value> = studios
                .iter()
                .map(|s| {
                    json!({
                        "Name": s.name,
                        "ServerId": state.config.server_id,
                        "Id": s.id,
                        "Type": "Studio",
                        "ChildCount": s.item_count,
                    })
                })
                .collect();
            Json(json!({
                "Items": items,
                "TotalRecordCount": total,
                "StartIndex": start_index,
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_similar_items_by_id(
    state: State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_similar_items(state, AxumPath((String::new(), item_id)), headers, query).await
}

pub async fn get_similar_items(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&item_id).ok().flatten() else {
        return Json(json!({ "Items": [], "TotalRecordCount": 0, "StartIndex": 0 })).into_response();
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let allowed = acl::visible_library_ids(&state.db, &user).unwrap_or(None);
    let limit = query
        .get("Limit")
        .or_else(|| query.get("limit"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(12);
    match state.db.find_similar_items(&item_id, allowed.as_deref(), limit) {
        Ok(items) => {
            let total = items.len();
            let dtos = item_dtos_batch(&state, &user.id, &items, false);
            Json(json!({
                "Items": dtos,
                "TotalRecordCount": total,
                "StartIndex": 0,
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

pub async fn get_ancestors_by_id(
    state: State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_ancestors(state, AxumPath((String::new(), item_id)), headers, query).await
}

pub async fn get_ancestors(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&item_id).ok().flatten() else {
        return Json(json!([])).into_response();
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let mut ancestors: Vec<Value> = Vec::new();
    if item.item_type == "Episode" {
        if let Some(ref pid) = item.parent_id {
            if let Ok(Some(season)) = state.db.get_media_item(pid) {
                ancestors.push(item_dto(&state, &user.id, &season, false));
            }
        }
        if let Some(ref sid) = item.series_id {
            if let Ok(Some(series)) = state.db.get_media_item(sid) {
                ancestors.push(item_dto(&state, &user.id, &series, false));
            }
        }
    } else if item.item_type == "Season" {
        if let Some(sid) = item.series_id.as_ref().or(item.parent_id.as_ref()) {
            if let Ok(Some(series)) = state.db.get_media_item(sid) {
                ancestors.push(item_dto(&state, &user.id, &series, false));
            }
        }
    }
    if let Ok(Some(lib)) = state.db.get_library(&item.library_id) {
        ancestors.push(library_view_dto(&state, &lib));
    }
    Json(ancestors).into_response()
}

pub async fn get_local_trailers_by_id(
    state: State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_local_trailers(state, AxumPath((String::new(), item_id)), headers, query).await
}

pub async fn get_local_trailers(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&item_id).ok().flatten() else {
        return Json(json!([])).into_response();
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let extras = state
        .db
        .list_media_extras_for_item(&item_id, Some(true))
        .unwrap_or_default();
    let out: Vec<Value> = extras.iter().map(|ex| extra_dto(&state, ex)).collect();
    Json(out).into_response()
}

pub async fn get_special_features_by_id(
    state: State<AppState>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    query: Query<HashMap<String, String>>,
) -> Response {
    get_special_features(state, AxumPath((String::new(), item_id)), headers, query).await
}

pub async fn get_special_features(
    State(state): State<AppState>,
    AxumPath((_user_id, item_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers, &query) {
        Ok(u) => u,
        Err(r) => return r,
    };
    let Some(item) = state.db.get_media_item(&item_id).ok().flatten() else {
        return Json(json!([])).into_response();
    };
    if !acl::can_access_library(&state.db, &user, &item.library_id).unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "无权访问该媒体条目");
    }
    let extras = state
        .db
        .list_media_extras_for_item(&item_id, Some(false))
        .unwrap_or_default();
    let out: Vec<Value> = extras.iter().map(|ex| extra_dto(&state, ex)).collect();
    Json(out).into_response()
}
