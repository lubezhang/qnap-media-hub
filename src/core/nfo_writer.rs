use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::AppPaths;
use crate::db::{Database, LibraryRecord, MediaItemRecord};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NfoExportResult {
    pub item_id: String,
    pub nfo_written: usize,
    pub artwork_written: usize,
    pub skipped: usize,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryNfoExportSummary {
    pub library_id: String,
    pub items_processed: usize,
    pub nfo_written: usize,
    pub artwork_written: usize,
    pub skipped: usize,
    pub failed: usize,
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        // 剔除 XML 1.0 禁止的控制字符（保留 \t \n \r），防止导出的 .nfo 被 Kodi/Infuse 拒绝解析
        if (ch < '\u{20}' && !matches!(ch, '\t' | '\n' | '\r'))
            || ch == '\u{FFFE}'
            || ch == '\u{FFFF}'
        {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn push_tag(out: &mut String, indent: &str, tag: &str, val: &str) {
    out.push_str(indent);
    out.push('<');
    out.push_str(tag);
    out.push('>');
    out.push_str(&xml_escape(val));
    out.push_str("</");
    out.push_str(tag);
    out.push_str(">\n");
}

fn push_people_xml(out: &mut String, item: &MediaItemRecord) {
    for p in &item.people {
        let name = p.name.trim();
        if name.is_empty() {
            continue;
        }
        match p.person_type.as_str() {
            "Director" => push_tag(out, "  ", "director", name),
            "Writer" => push_tag(out, "  ", "credits", name),
            _ => {
                out.push_str("  <actor>\n");
                push_tag(out, "    ", "name", name);
                if let Some(ref role) = p.role {
                    if !role.trim().is_empty() {
                        push_tag(out, "    ", "role", role.trim());
                    }
                }
                out.push_str("  </actor>\n");
            }
        }
    }
}

fn push_unique_ids(out: &mut String, item: &MediaItemRecord) {
    let mut wrote_default = false;
    if let Some(ref raw) = item.tmdb_id {
        let t = raw.trim();
        if !t.is_empty() {
            if t.bytes().all(|b| b.is_ascii_digit()) {
                out.push_str(&format!(
                    "  <uniqueid type=\"tmdb\" default=\"true\">{}</uniqueid>\n",
                    xml_escape(t)
                ));
                push_tag(out, "  ", "tmdbid", t);
                wrote_default = true;
            } else if let Some(tvm) = t.strip_prefix("tvmaze:") {
                let id_clean = tvm.trim();
                if !id_clean.is_empty() {
                    out.push_str(&format!(
                        "  <uniqueid type=\"tvmaze\" default=\"true\">{}</uniqueid>\n",
                        xml_escape(id_clean)
                    ));
                    wrote_default = true;
                }
            }
        }
    }
    if let Some(ref imdb) = item.imdb_id {
        let id_clean = imdb.trim();
        if !id_clean.is_empty() {
            let def = if wrote_default { "false" } else { "true" };
            out.push_str(&format!(
                "  <uniqueid type=\"imdb\" default=\"{def}\">{}</uniqueid>\n",
                xml_escape(id_clean)
            ));
            push_tag(out, "  ", "imdbid", id_clean);
        }
    }
}

pub fn render_movie_nfo(item: &MediaItemRecord, collection_names: &[String]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    push_tag(&mut out, "  ", "title", &item.title);
    if let Some(ref ot) = item.original_title {
        if !ot.trim().is_empty() {
            push_tag(&mut out, "  ", "originaltitle", ot.trim());
        }
    }
    if !item.sort_title.trim().is_empty() {
        push_tag(&mut out, "  ", "sorttitle", item.sort_title.trim());
    }
    if let Some(y) = item.year {
        push_tag(&mut out, "  ", "year", &y.to_string());
    }
    if let Some(ref pd) = item.premiere_date {
        if !pd.trim().is_empty() {
            push_tag(&mut out, "  ", "premiered", pd.trim());
        }
    }
    if let Some(ref tg) = item.tagline {
        if !tg.trim().is_empty() {
            push_tag(&mut out, "  ", "tagline", tg.trim());
        }
    }
    if let Some(ref ov) = item.overview {
        if !ov.trim().is_empty() {
            push_tag(&mut out, "  ", "plot", ov.trim());
        }
    }
    if let Some(ref cr) = item.content_rating {
        if !cr.trim().is_empty() {
            push_tag(&mut out, "  ", "mpaa", cr.trim());
        }
    }
    if let Some(r) = item.rating {
        push_tag(&mut out, "  ", "rating", &format!("{r:.1}"));
    }
    if let Some(ticks) = item.runtime_ticks {
        let mins = ticks / 600_000_000;
        if mins > 0 {
            push_tag(&mut out, "  ", "runtime", &mins.to_string());
        }
    }
    for g in &item.genres {
        if !g.trim().is_empty() {
            push_tag(&mut out, "  ", "genre", g.trim());
        }
    }
    for s in &item.studios {
        if !s.trim().is_empty() {
            push_tag(&mut out, "  ", "studio", s.trim());
        }
    }
    for cname in collection_names {
        if !cname.trim().is_empty() {
            out.push_str("  <set>\n");
            push_tag(&mut out, "    ", "name", cname.trim());
            out.push_str("  </set>\n");
        }
    }
    push_unique_ids(&mut out, item);
    push_people_xml(&mut out, item);
    out.push_str("</movie>\n");
    out
}

pub fn render_tvshow_nfo(item: &MediaItemRecord) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<tvshow>\n");
    push_tag(&mut out, "  ", "title", &item.title);
    if let Some(ref ot) = item.original_title {
        if !ot.trim().is_empty() {
            push_tag(&mut out, "  ", "originaltitle", ot.trim());
        }
    }
    if let Some(y) = item.year {
        push_tag(&mut out, "  ", "year", &y.to_string());
    }
    if let Some(ref pd) = item.premiere_date {
        if !pd.trim().is_empty() {
            push_tag(&mut out, "  ", "premiered", pd.trim());
        }
    }
    if let Some(ref ov) = item.overview {
        if !ov.trim().is_empty() {
            push_tag(&mut out, "  ", "plot", ov.trim());
        }
    }
    if let Some(ref cr) = item.content_rating {
        if !cr.trim().is_empty() {
            push_tag(&mut out, "  ", "mpaa", cr.trim());
        }
    }
    if let Some(r) = item.rating {
        push_tag(&mut out, "  ", "rating", &format!("{r:.1}"));
    }
    for g in &item.genres {
        if !g.trim().is_empty() {
            push_tag(&mut out, "  ", "genre", g.trim());
        }
    }
    for s in &item.studios {
        if !s.trim().is_empty() {
            push_tag(&mut out, "  ", "studio", s.trim());
        }
    }
    push_unique_ids(&mut out, item);
    push_people_xml(&mut out, item);
    out.push_str("</tvshow>\n");
    out
}

pub fn render_episode_nfo(item: &MediaItemRecord) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<episodedetails>\n");
    push_tag(&mut out, "  ", "title", &item.title);
    if let Some(sn) = item.season_number {
        push_tag(&mut out, "  ", "season", &sn.to_string());
    }
    if let Some(en) = item.episode_number {
        push_tag(&mut out, "  ", "episode", &en.to_string());
    }
    if let Some(ref pd) = item.premiere_date {
        if !pd.trim().is_empty() {
            push_tag(&mut out, "  ", "aired", pd.trim());
        }
    }
    if let Some(ref ov) = item.overview {
        if !ov.trim().is_empty() {
            push_tag(&mut out, "  ", "plot", ov.trim());
        }
    }
    if let Some(r) = item.rating {
        push_tag(&mut out, "  ", "rating", &format!("{r:.1}"));
    }
    push_unique_ids(&mut out, item);
    push_people_xml(&mut out, item);
    out.push_str("</episodedetails>\n");
    out
}

fn lib_roots(lib: &LibraryRecord) -> Vec<PathBuf> {
    lib.paths
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)))
        .collect()
}

fn ensure_dir_within_roots(dir: &Path, roots: &[PathBuf]) -> Result<(), String> {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if roots.iter().any(|r| canon.starts_with(r)) {
        Ok(())
    } else {
        Err(format!("拒绝写入媒体库目录之外的路径: {}", dir.display()))
    }
}

fn atomic_write_bytes(dest: &Path, bytes: &[u8], roots: &[PathBuf]) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| "目标路径缺少父目录".to_string())?;
    ensure_dir_within_roots(parent, roots)?;
    let tmp = parent.join(format!(".qmh-tmp-{}", Uuid::new_v4().simple()));
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败 {}: {e}", tmp.display()))?;
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("原子替换文件失败 {}: {e}", dest.display()));
    }
    Ok(())
}

fn copy_artwork_if_needed(
    src_opt: Option<&str>,
    dest: &Path,
    overwrite: bool,
    roots: &[PathBuf],
    res: &mut NfoExportResult,
) {
    let Some(src_str) = src_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let src = Path::new(src_str);
    if !src.is_file() {
        return;
    }
    if let (Ok(sc), Ok(dc)) = (fs::canonicalize(src), fs::canonicalize(dest)) {
        if sc == dc {
            return;
        }
    }
    if dest.exists() && !overwrite {
        res.skipped += 1;
        return;
    }
    if let Ok(bytes) = fs::read(src) {
        if atomic_write_bytes(dest, &bytes, roots).is_ok() {
            res.artwork_written += 1;
            res.files.push(dest.to_string_lossy().to_string());
        }
    }
}

fn infer_series_dir(ep_path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let canon = fs::canonicalize(ep_path).unwrap_or_else(|_| ep_path.to_path_buf());
    for root in roots {
        if let Some(dir) = crate::core::parser::infer_series_dir(root, &canon) {
            if dir.is_dir() {
                return Some(dir);
            }
        }
    }
    ep_path.parent().map(Path::to_path_buf)
}

pub fn export_item_nfo(
    db: &Database,
    _paths: &AppPaths,
    item_id: &str,
    include_artwork: bool,
    include_episodes: bool,
    overwrite: bool,
) -> Result<NfoExportResult, String> {
    let Some(item) = db.get_media_item(item_id)? else {
        return Err("未找到媒体条目".to_string());
    };
    let Some(lib) = db.get_library(&item.library_id)? else {
        return Err("未找到所属媒体库".to_string());
    };
    let roots = lib_roots(&lib);
    let mut res = NfoExportResult {
        item_id: item.id.clone(),
        ..Default::default()
    };

    match item.item_type.as_str() {
        "Movie" => {
            let files = db.list_media_files_for_item(&item.id)?;
            let Some(primary) = files.first() else {
                return Err("该电影没有关联的磁盘文件".to_string());
            };
            let vpath = Path::new(&primary.path);
            let Some(dir) = vpath.parent() else {
                return Err("无法解析电影所在目录".to_string());
            };
            let Some(stem) = vpath.file_stem().and_then(|s| s.to_str()) else {
                return Err("无法解析电影文件名".to_string());
            };
            ensure_dir_within_roots(dir, &roots)?;

            let col_names: Vec<String> = db
                .list_collection_ids_for_item(&item.id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|cid| db.get_collection(&cid).ok().flatten().map(|c| c.name))
                .collect();
            let nfo_path = dir.join(format!("{stem}.nfo"));
            if nfo_path.exists() && !overwrite {
                res.skipped += 1;
            } else {
                let xml = render_movie_nfo(&item, &col_names);
                atomic_write_bytes(&nfo_path, xml.as_bytes(), &roots)?;
                res.nfo_written += 1;
                res.files.push(nfo_path.to_string_lossy().to_string());
            }

            if include_artwork {
                let video_count = fs::read_dir(dir)
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| e.path().is_file() && crate::core::parser::has_video_extension(&e.path()))
                            .count()
                    })
                    .unwrap_or(1);
                let (poster_dest, fanart_dest) = if video_count <= 1 {
                    (dir.join("poster.jpg"), dir.join("fanart.jpg"))
                } else {
                    (dir.join(format!("{stem}-poster.jpg")), dir.join(format!("{stem}-fanart.jpg")))
                };
                copy_artwork_if_needed(
                    item.image_paths.primary.as_deref(),
                    &poster_dest,
                    overwrite,
                    &roots,
                    &mut res,
                );
                copy_artwork_if_needed(
                    item.image_paths.backdrop.as_deref(),
                    &fanart_dest,
                    overwrite,
                    &roots,
                    &mut res,
                );
            }
        }
        "Series" => {
            let eps = db.list_episodes_for_series(&item.id)?;
            let mut series_dir_opt: Option<PathBuf> = None;
            for ep in &eps {
                if let Ok(files) = db.list_media_files_for_item(&ep.id) {
                    if let Some(f) = files.first() {
                        series_dir_opt = infer_series_dir(Path::new(&f.path), &roots);
                        if series_dir_opt.is_some() {
                            break;
                        }
                    }
                }
            }
            let Some(series_dir) = series_dir_opt else {
                return Err("无法定位剧集磁盘目录".to_string());
            };
            ensure_dir_within_roots(&series_dir, &roots)?;
            let nfo_path = series_dir.join("tvshow.nfo");
            if nfo_path.exists() && !overwrite {
                res.skipped += 1;
            } else {
                let xml = render_tvshow_nfo(&item);
                atomic_write_bytes(&nfo_path, xml.as_bytes(), &roots)?;
                res.nfo_written += 1;
                res.files.push(nfo_path.to_string_lossy().to_string());
            }
            if include_artwork {
                copy_artwork_if_needed(
                    item.image_paths.primary.as_deref(),
                    &series_dir.join("poster.jpg"),
                    overwrite,
                    &roots,
                    &mut res,
                );
                copy_artwork_if_needed(
                    item.image_paths.backdrop.as_deref(),
                    &series_dir.join("fanart.jpg"),
                    overwrite,
                    &roots,
                    &mut res,
                );
            }
            if include_episodes {
                for ep in eps {
                    let files = db.list_media_files_for_item(&ep.id).unwrap_or_default();
                    let Some(f) = files.first() else {
                        continue;
                    };
                    let vp = Path::new(&f.path);
                    let (Some(dir), Some(stem)) =
                        (vp.parent(), vp.file_stem().and_then(|s| s.to_str()))
                    else {
                        continue;
                    };
                    if ensure_dir_within_roots(dir, &roots).is_err() {
                        continue;
                    }
                    let ep_nfo = dir.join(format!("{stem}.nfo"));
                    if ep_nfo.exists() && !overwrite {
                        res.skipped += 1;
                    } else {
                        let xml = render_episode_nfo(&ep);
                        if atomic_write_bytes(&ep_nfo, xml.as_bytes(), &roots).is_ok() {
                            res.nfo_written += 1;
                            res.files.push(ep_nfo.to_string_lossy().to_string());
                        }
                    }
                    if include_artwork {
                        copy_artwork_if_needed(
                            ep.image_paths.thumb.as_deref().or(ep.image_paths.primary.as_deref()),
                            &dir.join(format!("{stem}-thumb.jpg")),
                            overwrite,
                            &roots,
                            &mut res,
                        );
                    }
                }
            }
        }
        "Episode" => {
            let files = db.list_media_files_for_item(&item.id)?;
            let Some(f) = files.first() else {
                return Err("该分集没有关联的磁盘文件".to_string());
            };
            let vp = Path::new(&f.path);
            let (Some(dir), Some(stem)) = (vp.parent(), vp.file_stem().and_then(|s| s.to_str()))
            else {
                return Err("无法解析分集目录或文件名".to_string());
            };
            ensure_dir_within_roots(dir, &roots)?;
            let nfo_path = dir.join(format!("{stem}.nfo"));
            if nfo_path.exists() && !overwrite {
                res.skipped += 1;
            } else {
                let xml = render_episode_nfo(&item);
                atomic_write_bytes(&nfo_path, xml.as_bytes(), &roots)?;
                res.nfo_written += 1;
                res.files.push(nfo_path.to_string_lossy().to_string());
            }
            if include_artwork {
                copy_artwork_if_needed(
                    item.image_paths.thumb.as_deref().or(item.image_paths.primary.as_deref()),
                    &dir.join(format!("{stem}-thumb.jpg")),
                    overwrite,
                    &roots,
                    &mut res,
                );
            }
        }
        _ => return Err("仅支持电影、剧集或分集导出 NFO".to_string()),
    }
    Ok(res)
}

pub fn export_library_nfo(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    include_artwork: bool,
    overwrite: bool,
) -> Result<LibraryNfoExportSummary, String> {
    let Some(_lib) = db.get_library(library_id)? else {
        return Err("媒体库不存在".to_string());
    };
    let items = db.list_items_in_library(library_id)?;
    let mut summary = LibraryNfoExportSummary {
        library_id: library_id.to_string(),
        ..Default::default()
    };
    for it in items {
        if !matches!(it.item_type.as_str(), "Movie" | "Series") {
            continue;
        }
        summary.items_processed += 1;
        match export_item_nfo(db, paths, &it.id, include_artwork, true, overwrite) {
            Ok(r) => {
                summary.nfo_written += r.nfo_written;
                summary.artwork_written += r.artwork_written;
                summary.skipped += r.skipped;
            }
            Err(e) => {
                summary.failed += 1;
                tracing::debug!(item_id = %it.id, error = %e, "导出单条 NFO 跳过或失败");
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{ImagePaths, MediaItemRecord};

    #[test]
    fn nfo_strips_illegal_xml_control_chars_and_classifies_non_tmdb_ids() {
        let item = MediaItemRecord {
            id: "s1".to_string(),
            library_id: "l1".to_string(),
            parent_id: None,
            series_id: None,
            item_type: "Series".to_string(),
            title: "测试\x00剧集\x07".to_string(),
            original_title: None,
            sort_title: "测试剧集".to_string(),
            year: Some(2024),
            overview: Some("第一行\n第二行\x0B非法控制符".to_string()),
            premiere_date: None,
            runtime_ticks: None,
            rating: None,
            season_number: None,
            episode_number: None,
            tmdb_id: Some("tvmaze:12345".to_string()),
            imdb_id: Some("tt9999999".to_string()),
            plex_guid: None,
            metadata_locked: false,
            genres: vec![],
            people: vec![],
            studios: vec![],
            image_paths: ImagePaths::default(),
            trashed_at: None,
            tagline: None,
            content_rating: None,
            locked_fields: vec![],
            labels: vec![],
            item_prefs: serde_json::json!({}),
            date_added: String::new(),
            updated_at: String::new(),
        };
        let xml = render_tvshow_nfo(&item);
        assert!(!xml.contains('\x00'));
        assert!(!xml.contains('\x07'));
        assert!(!xml.contains('\x0B'));
        assert!(xml.contains("<title>测试剧集</title>"));
        assert!(xml.contains("<uniqueid type=\"tvmaze\" default=\"true\">12345</uniqueid>"));
        assert!(!xml.contains("<tmdbid>"));
        assert!(xml.contains("<uniqueid type=\"imdb\" default=\"false\">tt9999999</uniqueid>"));
    }
}
