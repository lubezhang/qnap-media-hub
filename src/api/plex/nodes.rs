use std::collections::HashMap;

use axum::http::HeaderMap;

use crate::api::plex::xml::PlexNode;
use crate::api::AppState;
use crate::db::{
    BatchLoadOpts, CollectionRecord, LibraryRecord, MediaBatchContext, MediaItemRecord,
    PlaylistRecord,
};

pub(super) fn plex_type_and_tag(item_type: &str) -> (&'static str, &'static str) {
    crate::core::dict::plex_item_type_and_tag(item_type)
}

pub(super) fn plex_section_type(collection_type: &str) -> &'static str {
    crate::core::dict::plex_section_type(collection_type)
}

pub(super) fn pagination(headers: &HeaderMap, query: &HashMap<String, String>) -> (usize, usize) {
    let start = headers
        .get("x-plex-container-start")
        .and_then(|v| v.to_str().ok())
        .or_else(|| query.get("X-Plex-Container-Start").map(|s| s.as_str()))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let size = headers
        .get("x-plex-container-size")
        .and_then(|v| v.to_str().ok())
        .or_else(|| query.get("X-Plex-Container-Size").map(|s| s.as_str()))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    (start, size)
}

pub(super) fn section_node(lib: &LibraryRecord) -> PlexNode {
    PlexNode::new("Directory")
        .str("key", &lib.id)
        .str("type", plex_section_type(&lib.collection_type))
        .str("title", &lib.name)
        .str(
            "agent",
            crate::core::dict::resolved_plex_agent(&lib.agent, &lib.collection_type),
        )
        .str("scanner", "QnapMediaHub")
        .str(
            "language",
            lib.language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(crate::core::dict::DEFAULT_SCRAPE_LANGUAGE),
        )
        .str("uuid", &lib.id)
        .bool("refreshing", false)
        .child(PlexNode::new("Location").str("id", &lib.id).str("path", lib.paths.first().cloned().unwrap_or_default()))
}

pub(super) fn collection_node(col: &CollectionRecord) -> PlexNode {
    PlexNode::new("Directory")
        .str("ratingKey", &col.id)
        .str("key", format!("/library/collections/{}/children", col.id))
        .str("type", "collection")
        .str("title", &col.name)
        .opt_str("summary", col.overview.as_deref())
        .int("childCount", col.item_count)
        .opt_str(
            "thumb",
            col.poster_path
                .as_ref()
                .map(|_| format!("/library/metadata/{}/thumb", col.id)),
        )
}

pub(super) fn playlist_node(pl: &PlaylistRecord) -> PlexNode {
    PlexNode::new("Playlist")
        .str("ratingKey", &pl.id)
        .str("key", format!("/playlists/{}/items", pl.id))
        .str("type", "playlist")
        .str("title", &pl.name)
        .opt_str("summary", pl.summary.as_deref())
        .str("playlistType", &pl.playlist_type)
        .int("leafCount", pl.item_count)
        .bool("smart", false)
}

pub(crate) fn build_item_xml_node(
    state: &AppState,
    user_id: &str,
    item: &MediaItemRecord,
    include_media: bool,
) -> PlexNode {
    item_node(state, user_id, item, include_media)
}

pub(super) fn item_nodes_batch(
    state: &AppState,
    user_id: &str,
    items: &[MediaItemRecord],
    include_media: bool,
) -> Vec<PlexNode> {
    if items.is_empty() {
        return Vec::new();
    }
    let ctx = state
        .db
        .load_media_batch_context(
            user_id,
            items,
            BatchLoadOpts {
                files_and_streams: include_media,
                subtitles: include_media,
                stream_prefs: include_media,
                parent_series_titles: true,
                ..Default::default()
            },
        )
        .unwrap_or_default();
    items
        .iter()
        .map(|it| item_node_with_ctx(it, include_media, &ctx))
        .collect()
}

pub(super) fn item_node(state: &AppState, user_id: &str, item: &MediaItemRecord, include_media: bool) -> PlexNode {
    item_nodes_batch(state, user_id, std::slice::from_ref(item), include_media)
        .into_iter()
        .next()
        .unwrap_or_else(|| PlexNode::new("Video"))
}

pub(super) fn item_node_with_ctx(
    item: &MediaItemRecord,
    include_media: bool,
    ctx: &MediaBatchContext,
) -> PlexNode {
    let (ptype, tag) = plex_type_and_tag(&item.item_type);
    let ud = ctx.user_data.get(&item.id).cloned().unwrap_or_default();
    let duration_ms = item.runtime_ticks.map(|t| t / 10_000);
    let view_offset_ms = ud.position_ticks / 10_000;

    let guid = item
        .plex_guid
        .clone()
        .unwrap_or_else(|| format!("local://{}", item.id));
    let mut node = PlexNode::new(tag)
        .str("ratingKey", &item.id)
        .str("key", format!("/library/metadata/{}", item.id))
        .str("guid", guid)
        .str("type", ptype)
        .str("title", &item.title)
        .opt_str("originalTitle", item.original_title.as_deref())
        .opt_str("tagline", item.tagline.as_deref())
        .opt_str("contentRating", item.content_rating.as_deref())
        .opt_str("summary", item.overview.as_deref())
        .opt_int("year", item.year.map(|y| y as i64))
        .opt_float("rating", item.rating)
        .opt_int("duration", duration_ms)
        .opt_str("originallyAvailableAt", item.premiere_date.as_deref())
        .str("librarySectionID", &item.library_id)
        .int("viewCount", ud.play_count as i64)
        .opt_int("index", item.episode_number.or(item.season_number).map(|n| n as i64))
        .opt_int("parentIndex", if item.item_type == "Episode" { item.season_number.map(|n| n as i64) } else { None })
        .opt_str("parentRatingKey", item.parent_id.as_deref())
        .opt_str("grandparentRatingKey", item.series_id.as_deref());

    if view_offset_ms > 0 && !ud.played {
        node = node.int("viewOffset", view_offset_ms);
    }
    if item.image_paths.primary.is_some() || item.image_paths.thumb.is_some() || item.series_id.is_some() {
        node = node.str("thumb", format!("/library/metadata/{}/thumb", item.id));
    }
    if item.image_paths.backdrop.is_some() || item.series_id.is_some() {
        node = node.str("art", format!("/library/metadata/{}/art", item.id));
    }

    if item.item_type == "Episode" {
        if let Some(sid) = &item.series_id {
            if let Some(title) = ctx.titles_by_id.get(sid) {
                node = node.str("grandparentTitle", title);
            }
        }
    }

    if let Some(ref tid) = item.tmdb_id {
        if tid.bytes().all(|b| b.is_ascii_digit()) {
            node = node.child(PlexNode::new("Guid").str("id", format!("tmdb://{tid}")));
        }
    }
    if let Some(ref iid) = item.imdb_id {
        if iid.starts_with("tt") {
            node = node.child(PlexNode::new("Guid").str("id", format!("imdb://{iid}")));
        }
    }
    for g in &item.genres {
        node = node.child(PlexNode::new("Genre").str("tag", g));
    }
    for p in &item.people {
        let child = match p.person_type.as_str() {
            "Director" => PlexNode::new("Director")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            "Writer" => PlexNode::new("Writer")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            "Producer" => PlexNode::new("Producer")
                .str("tag", &p.name)
                .opt_str("thumb", p.thumb.as_deref()),
            _ => PlexNode::new("Role")
                .str("tag", &p.name)
                .opt_str("role", p.role.as_deref())
                .opt_str("thumb", p.thumb.as_deref()),
        };
        node = node.child(child);
    }

    if include_media && matches!(item.item_type.as_str(), "Movie" | "Episode") {
        if let Some(files) = ctx.files_by_item.get(&item.id) {
            for f in files {
                let mut media = PlexNode::new("Media")
                    .str("id", &f.id)
                    .str("container", &f.container)
                    .opt_int("duration", f.duration_ms.or(duration_ms))
                    .opt_int("bitrate", f.bitrate.map(|b| b / 1000))
                    .opt_int("width", f.width.map(|w| w as i64))
                    .opt_int("height", f.height.map(|h| h as i64))
                    .opt_str("videoCodec", f.video_codec.as_deref())
                    .opt_str("audioCodec", f.audio_codec.as_deref())
                    .bool("selected", true);

                let part_key = format!(
                    "/library/parts/{}/{}/file.{}",
                    f.id, f.mtime_ms, f.container
                );
                let mut part = PlexNode::new("Part")
                    .str("id", &f.id)
                    .str("key", part_key)
                    .str("file", &f.path)
                    .str("container", &f.container)
                    .int("size", f.size)
                    .opt_int("duration", f.duration_ms.or(duration_ms));

                let stream_pref = ctx.stream_prefs_by_file.get(&f.id);
                let pref_audio = stream_pref.as_ref().and_then(|p| p.audio_stream_index);
                let pref_sub = stream_pref
                    .as_ref()
                    .and_then(|p| p.subtitle_stream_key.as_deref());

                if let Some(streams) = ctx.streams_by_file.get(&f.id) {
                    for s in streams {
                        let st_type = match s.stream_type.as_str() {
                            "Video" => 1,
                            "Audio" => 2,
                            "Subtitle" => 3,
                            _ => 0,
                        };
                        let is_selected = match st_type {
                            1 => true,
                            2 => pref_audio == Some(s.stream_index)
                                || (pref_audio.is_none() && s.is_default),
                            3 => pref_sub == Some(format!("int:{}", s.stream_index).as_str()),
                            _ => false,
                        };
                        let mut snode = PlexNode::new("Stream")
                            .int("id", s.stream_index as i64)
                            .int("streamType", st_type)
                            .opt_str("codec", s.codec.as_deref())
                            .opt_str("language", s.language.as_deref())
                            .opt_str("title", s.title.as_deref())
                            .opt_int("width", s.width.map(|v| v as i64))
                            .opt_int("height", s.height.map(|v| v as i64))
                            .opt_int("bitDepth", s.bit_depth.map(|v| v as i64))
                            .opt_str("colorTrc", s.color_transfer.as_deref())
                            .opt_str("colorPrimaries", s.color_primaries.as_deref())
                            .opt_int("channels", s.channels.map(|v| v as i64))
                            .opt_str("audioChannelLayout", s.channel_layout.as_deref())
                            .opt_str("profile", s.profile.as_deref())
                            .bool("default", s.is_default)
                            .bool("forced", s.is_forced);
                        if is_selected {
                            snode = snode.bool("selected", true);
                        }
                        part = part.child(snode);
                    }
                }
                if let Some(subs) = ctx.subtitles_by_file.get(&f.id) {
                    for sub in subs {
                        let key_str = format!("ext:{}", sub.sub_index);
                        let is_selected = pref_sub == Some(key_str.as_str())
                            || (pref_sub.is_none() && sub.is_default);
                        let mut snode = PlexNode::new("Stream")
                            .int("id", sub.sub_index as i64)
                            .int("streamType", 3)
                            .str("codec", &sub.format)
                            .opt_str("language", sub.language.as_deref())
                            .opt_str("title", sub.title.as_deref())
                            .bool("default", sub.is_default)
                            .bool("forced", sub.is_forced)
                            .str(
                                "key",
                                format!(
                                    "/api/stream/subtitles/{}/{}/{}.vtt",
                                    item.id, f.id, sub.sub_index
                                ),
                            );
                        if is_selected {
                            snode = snode.bool("selected", true);
                        }
                        part = part.child(snode);
                    }
                }
                media = media.child(part);
                node = node.child(media);
            }
        }
    }

    node
}

