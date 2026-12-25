use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;

use crate::db::{ImagePaths, PersonEntry};

#[derive(Debug, Clone, Default)]
pub struct NfoMetadata {
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub tagline: Option<String>,
    pub mpaa: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub premiere_date: Option<String>,
    pub runtime_minutes: Option<i64>,
    pub rating: Option<f64>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub tmdb_collection_id: Option<String>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub people: Vec<PersonEntry>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub collection_name: Option<String>,
    pub collection_overview: Option<String>,
}

fn re_imdb_fallback() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(tt[0-9]{7,10})\b").unwrap())
}

pub fn find_movie_nfo(video_path: &Path) -> Option<PathBuf> {
    let dir = video_path.parent()?;
    let stem = video_path.file_stem()?.to_str()?;
    let exact = dir.join(format!("{stem}.nfo"));
    if exact.is_file() {
        return Some(exact);
    }
    let movie_nfo = dir.join("movie.nfo");
    if movie_nfo.is_file() {
        return Some(movie_nfo);
    }
    // 兼容 Plex：当目录仅含单部电影时，接受目录下任意 .nfo 文件（如场景 release.nfo）
    let mut nf_files = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("nfo"))
                    .unwrap_or(false)
            {
                nf_files.push(p);
            }
        }
    }
    if nf_files.len() == 1 {
        return nf_files.into_iter().next();
    }
    None
}

pub fn find_tvshow_nfo(series_dir: &Path) -> Option<PathBuf> {
    let p = series_dir.join("tvshow.nfo");
    p.is_file().then_some(p)
}

pub fn find_season_nfo(
    series_dir: &Path,
    season_dir: Option<&Path>,
    season_number: i32,
) -> Option<PathBuf> {
    if let Some(sd) = season_dir {
        let p = sd.join("season.nfo");
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = [
        series_dir.join(format!("season{season_number:02}.nfo")),
        series_dir.join(format!("season-{season_number:02}.nfo")),
        series_dir.join(format!("season{season_number}.nfo")),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

pub fn find_episode_nfo(video_path: &Path) -> Option<PathBuf> {
    let dir = video_path.parent()?;
    let stem = video_path.file_stem()?.to_str()?;
    let p = dir.join(format!("{stem}.nfo"));
    p.is_file().then_some(p)
}

pub fn parse_nfo_file(path: &Path) -> Option<NfoMetadata> {
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > 2 * 1024 * 1024 {
        tracing::warn!(path = %path.display(), "NFO 文件超过 2MB 上限，已跳过");
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    Some(parse_nfo_str(&content))
}

pub fn parse_nfo_str(xml: &str) -> NfoMetadata {
    let mut meta = NfoMetadata::default();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut stack: Vec<String> = Vec::new();
    let mut cur_actor_name: Option<String> = None;
    let mut cur_actor_role: Option<String> = None;
    let mut cur_actor_thumb: Option<String> = None;
    let mut cur_uid_type: Option<String> = None;
    let mut cur_uid_default = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "actor" {
                    cur_actor_name = None;
                    cur_actor_role = None;
                    cur_actor_thumb = None;
                } else if tag == "uniqueid" {
                    cur_uid_type = None;
                    cur_uid_default = false;
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
                        let v = attr.unescape_value().unwrap_or_default().to_ascii_lowercase();
                        if k == "type" {
                            cur_uid_type = Some(v);
                        } else if k == "default" {
                            cur_uid_default = v == "true" || v == "1";
                        }
                    }
                }
                stack.push(tag);
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "actor" {
                    if let Some(name) = cur_actor_name.take().filter(|s| !s.is_empty()) {
                        meta.people.push(PersonEntry {
                            name,
                            role: cur_actor_role.take().filter(|s| !s.is_empty()),
                            person_type: "Actor".to_string(),
                            thumb: cur_actor_thumb.take().filter(|s| !s.is_empty()),
                        });
                    }
                }
                stack.pop();
            }
            Ok(Event::Text(t)) => {
                let text = t.unescape().unwrap_or_default().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                let parent = stack
                    .len()
                    .checked_sub(2)
                    .and_then(|i| stack.get(i))
                    .map(|s| s.as_str());
                let cur = stack.last().map(|s| s.as_str()).unwrap_or("");

                match (parent, cur) {
                    (Some("actor"), "name") => cur_actor_name = Some(text),
                    (Some("actor"), "role") => cur_actor_role = Some(text),
                    (Some("actor"), "thumb") => cur_actor_thumb = Some(text),
                    (Some("set"), "name") if meta.collection_name.is_none() => {
                        meta.collection_name = Some(text);
                    }
                    (Some("set"), "overview") if meta.collection_overview.is_none() => {
                        meta.collection_overview = Some(text);
                    }
                    (Some("rating"), "value") if meta.rating.is_none() => {
                        meta.rating = text.parse::<f64>().ok();
                    }
                    (_, "set") if meta.collection_name.is_none() => {
                        meta.collection_name = Some(text);
                    }
                    (None | Some("movie") | Some("tvshow") | Some("episodedetails") | Some("season"), "title")
                        if meta.title.is_none() =>
                    {
                        meta.title = Some(text)
                    }
                    (None | Some("movie") | Some("tvshow") | Some("episodedetails") | Some("season"), "originaltitle")
                        if meta.original_title.is_none() =>
                    {
                        meta.original_title = Some(text)
                    }
                    (_, "tagline") if meta.tagline.is_none() => meta.tagline = Some(text),
                    (_, "mpaa") if meta.mpaa.is_none() => meta.mpaa = Some(text),
                    (_, "plot") if meta.overview.is_none() => meta.overview = Some(text),
                    (_, "outline") if meta.overview.is_none() => meta.overview = Some(text),
                    (_, "year") if meta.year.is_none() => meta.year = text.parse::<i32>().ok(),
                    (_, "premiered") | (_, "releasedate") | (_, "aired")
                        if meta.premiere_date.is_none() =>
                    {
                        if meta.year.is_none() {
                            if let Some(y) = text.get(..4) {
                                meta.year = y.parse::<i32>().ok();
                            }
                        }
                        meta.premiere_date = Some(text);
                    }
                    (_, "runtime") if meta.runtime_minutes.is_none() => {
                        meta.runtime_minutes = text.parse::<i64>().ok();
                    }
                    (_, "rating") if meta.rating.is_none() => {
                        meta.rating = text.parse::<f64>().ok();
                    }
                    (_, "tmdbid") if meta.tmdb_id.is_none() => meta.tmdb_id = Some(text),
                    (_, "imdbid") if meta.imdb_id.is_none() => meta.imdb_id = Some(text),
                    (_, "tvdbid") if meta.tvdb_id.is_none() => meta.tvdb_id = Some(text),
                    (_, "tmdbcolid") if meta.tmdb_collection_id.is_none() => {
                        meta.tmdb_collection_id = Some(text)
                    }
                    (_, "uniqueid") => match cur_uid_type.as_deref() {
                        Some("tmdb") => meta.tmdb_id = Some(text),
                        Some("imdb") => meta.imdb_id = Some(text),
                        Some("tvdb") => meta.tvdb_id = Some(text),
                        _ if cur_uid_default && meta.imdb_id.is_none() => {
                            if text.starts_with("tt") {
                                meta.imdb_id = Some(text);
                            }
                        }
                        _ => {}
                    },
                    (_, "genre") => meta.genres.push(text),
                    (_, "studio") => meta.studios.push(text),
                    (_, "director") => meta.people.push(PersonEntry {
                        name: text,
                        role: None,
                        person_type: "Director".to_string(),
                        thumb: None,
                    }),
                    (_, "writer") | (_, "credits") => meta.people.push(PersonEntry {
                        name: text,
                        role: None,
                        person_type: "Writer".to_string(),
                        thumb: None,
                    }),
                    (_, "producer") => meta.people.push(PersonEntry {
                        name: text,
                        role: None,
                        person_type: "Producer".to_string(),
                        thumb: None,
                    }),
                    (_, "season") if meta.season.is_none() => meta.season = text.parse::<i32>().ok(),
                    (_, "episode") if meta.episode.is_none() => {
                        meta.episode = text.parse::<i32>().ok()
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    // 纯文本场景 NFO 兜底提取 IMDb ID（对齐 Plex Movie Scanner checkNfoFile）
    if meta.imdb_id.is_none() {
        if let Some(cap) = re_imdb_fallback().captures(xml) {
            meta.imdb_id = Some(cap[1].to_string());
        }
    }

    meta
}

const VIDEO_EXT_SUFFIXES: &[&str] = &[
    ".mkv", ".mp4", ".avi", ".mov", ".ts", ".m2ts", ".iso", ".rmvb", ".wmv", ".flv", ".webm",
];

const RELEASE_TAGS: &[&str] = &[
    "1080p", "2160p", "720p", "480p", "x264", "x265", "h264", "h265", "hevc", "avc", "bluray",
    "bdrip", "webrip", "hdrip", "dvdrip", "remux", "dts", "dtshd", "truehd", "atmos", "ddp5",
    "aac2",
];

/// 判断标题是否看起来像未经清洗的原始文件名/发布名（例如 `Mojin.The.Worm.Valley.2018.1080p`、`Attack.on.Titan.THE.LAST.ATTACK`）。
/// 刻意放行 `Mr. & Mrs. Smith`、`Dr. Strangelove`、`S.H.I.E.L.D.`、`Ne Zha 2`、`封神第一部：朝歌风云` 等正常片名。
pub fn looks_like_raw_filename_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if VIDEO_EXT_SUFFIXES.iter().any(|ext| lower.ends_with(ext)) {
        return true;
    }
    if lower.contains("web-dl") {
        return true;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut dot_joins = 0usize;
    let mut dots = 0usize;
    let mut spaces = 0usize;
    let mut underscores = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '.' => {
                let prev_is_dot = i > 0 && chars[i - 1] == '.';
                let next_is_dot = i + 1 < chars.len() && chars[i + 1] == '.';
                if !prev_is_dot && !next_is_dot {
                    dots += 1;
                    if i > 0
                        && i + 1 < chars.len()
                        && !chars[i - 1].is_whitespace()
                        && !chars[i + 1].is_whitespace()
                    {
                        dot_joins += 1;
                    }
                }
            }
            ' ' => spaces += 1,
            '_' => underscores += 1,
            _ => {}
        }
    }
    if dot_joins >= 2
        && dots > spaces
        && trimmed.split('.').any(|seg| seg.chars().count() >= 3)
    {
        return true;
    }
    if underscores >= 2 && spaces == 0 {
        return true;
    }
    for tok in lower.split(['.', '_', '-', ' ', '[', ']', '(', ')']) {
        if RELEASE_TAGS.contains(&tok) {
            return true;
        }
    }
    false
}

/// 判断给定标题是否应视为文件名占位/污染标题（含 NFO 直接回声原始带点号/下划线的文件主干名）。
pub fn is_filename_like_title(title: &str, raw_file_stem: &str) -> bool {
    if looks_like_raw_filename_title(title) {
        return true;
    }
    let stem = raw_file_stem.trim();
    if !stem.is_empty()
        && title.trim().eq_ignore_ascii_case(stem)
        && (stem.contains('.') || stem.contains('_') || looks_like_raw_filename_title(stem))
    {
        return true;
    }
    false
}

const IMG_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "tbn"];

fn find_first_image(dir: &Path, stems: &[String]) -> Option<String> {
    for stem in stems {
        for ext in IMG_EXTS {
            let p = dir.join(format!("{stem}.{ext}"));
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
            let p1 = dir.join(format!("{stem}-1.{ext}"));
            if p1.is_file() {
                return Some(p1.to_string_lossy().to_string());
            }
        }
    }
    None
}

pub fn discover_movie_images(video_path: &Path) -> ImagePaths {
    let Some(dir) = video_path.parent() else {
        return ImagePaths::default();
    };
    let stem = video_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let primary = find_first_image(
        dir,
        &[
            format!("{stem}-poster"),
            stem.to_string(),
            "poster".to_string(),
            "default".to_string(),
            "cover".to_string(),
            "movie".to_string(),
            "folder".to_string(),
        ],
    );
    let backdrop = find_first_image(
        dir,
        &[
            format!("{stem}-fanart"),
            format!("{stem}-backdrop"),
            "fanart".to_string(),
            "art".to_string(),
            "background".to_string(),
            "backdrop".to_string(),
        ],
    );
    let logo = find_first_image(
        dir,
        &[
            format!("{stem}-clearlogo"),
            format!("{stem}-logo"),
            "clearlogo".to_string(),
            "logo".to_string(),
        ],
    );
    ImagePaths {
        primary,
        backdrop,
        logo,
        thumb: None,
    }
}

pub fn discover_series_images(series_dir: &Path) -> ImagePaths {
    let primary = find_first_image(
        series_dir,
        &[
            "show".to_string(),
            "poster".to_string(),
            "default".to_string(),
            "cover".to_string(),
            "folder".to_string(),
        ],
    );
    let backdrop = find_first_image(
        series_dir,
        &[
            "fanart".to_string(),
            "art".to_string(),
            "background".to_string(),
            "backdrop".to_string(),
        ],
    );
    let logo = find_first_image(
        series_dir,
        &["clearlogo".to_string(), "logo".to_string()],
    );
    ImagePaths {
        primary,
        backdrop,
        logo,
        thumb: None,
    }
}

pub fn discover_season_images_with_dir(
    series_dir: &Path,
    season_dir: Option<&Path>,
    season_number: i32,
) -> ImagePaths {
    let mut primary = None;
    if let Some(sd) = season_dir {
        primary = find_first_image(sd, &["poster".to_string(), "folder".to_string()]);
    }
    if primary.is_none() {
        let stems = if season_number == 0 {
            vec![
                "season-specials-poster".to_string(),
                "season-specials".to_string(),
                "season00-poster".to_string(),
                "season-00-poster".to_string(),
            ]
        } else {
            vec![
                format!("season{season_number:02}-poster"),
                format!("season-{season_number:02}-poster"),
                format!("season{season_number}-poster"),
                format!("season-{season_number}-poster"),
                format!("season{season_number:02}"),
            ]
        };
        primary = find_first_image(series_dir, &stems);
    }
    ImagePaths {
        primary,
        ..Default::default()
    }
}

pub fn discover_episode_images(video_path: &Path) -> ImagePaths {
    let Some(dir) = video_path.parent() else {
        return ImagePaths::default();
    };
    let stem = video_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let thumb = find_first_image(dir, &[format!("{stem}-thumb"), stem.to_string()]);
    ImagePaths {
        primary: thumb.clone(),
        thumb,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kodi_movie_nfo() {
        let xml = r#"
        <movie>
          <title>盗梦空间</title>
          <originaltitle>Inception</originaltitle>
          <tagline>Your mind is the scene of the crime.</tagline>
          <mpaa>PG-13</mpaa>
          <year>2010</year>
          <plot>造梦师潜入梦境窃取机密。</plot>
          <runtime>148</runtime>
          <ratings><rating name="imdb" default="true"><value>8.8</value></rating></ratings>
          <uniqueid type="tmdb" default="true">27205</uniqueid>
          <uniqueid type="imdb">tt1375666</uniqueid>
          <uniqueid type="tvdb">9999</uniqueid>
          <genre>科幻</genre>
          <set><name>诺兰精选</name><overview>导演合集</overview></set>
          <actor><name>莱昂纳多</name><role>Cobb</role><thumb>https://example.com/leo.jpg</thumb></actor>
          <writer>Christopher Nolan</writer>
        </movie>"#;
        let m = parse_nfo_str(xml);
        assert_eq!(m.title.as_deref(), Some("盗梦空间"));
        assert_eq!(m.original_title.as_deref(), Some("Inception"));
        assert_eq!(m.tagline.as_deref(), Some("Your mind is the scene of the crime."));
        assert_eq!(m.mpaa.as_deref(), Some("PG-13"));
        assert_eq!(m.year, Some(2010));
        assert_eq!(m.rating, Some(8.8));
        assert_eq!(m.tmdb_id.as_deref(), Some("27205"));
        assert_eq!(m.imdb_id.as_deref(), Some("tt1375666"));
        assert_eq!(m.tvdb_id.as_deref(), Some("9999"));
        assert_eq!(m.runtime_minutes, Some(148));
        assert_eq!(m.genres, vec!["科幻"]);
        assert_eq!(m.collection_name.as_deref(), Some("诺兰精选"));
        assert_eq!(m.collection_overview.as_deref(), Some("导演合集"));
        assert_eq!(m.people.len(), 2);
        assert_eq!(m.people[0].thumb.as_deref(), Some("https://example.com/leo.jpg"));
        assert_eq!(m.people[1].thumb, None);
    }

    #[test]
    fn extracts_imdb_from_plaintext_scene_nfo() {
        let raw = "Release Group Info\nIMDb: https://www.imdb.com/title/tt0816692/\nEnjoy!";
        let m = parse_nfo_str(raw);
        assert_eq!(m.imdb_id.as_deref(), Some("tt0816692"));
    }

    #[test]
    fn ignores_nested_streamdetails_title_and_reads_root_movie_title() {
        let nested_only = r#"
        <movie>
          <year>2018</year>
          <fileinfo><streamdetails><video><title>Mojin.The.Worm.Valley.2018.1080p</title></video></streamdetails></fileinfo>
          <uniqueid type="imdb">tt1160419</uniqueid>
        </movie>"#;
        let m1 = parse_nfo_str(nested_only);
        assert_eq!(m1.title, None);
        assert_eq!(m1.imdb_id.as_deref(), Some("tt1160419"));

        let with_root = r#"
        <movie>
          <fileinfo><streamdetails><video><title>wrong.track.title</title></video></streamdetails></fileinfo>
          <title>云南虫谷</title>
          <originaltitle>Mojin: The Worm Valley</originaltitle>
        </movie>"#;
        let m2 = parse_nfo_str(with_root);
        assert_eq!(m2.title.as_deref(), Some("云南虫谷"));
        assert_eq!(m2.original_title.as_deref(), Some("Mojin: The Worm Valley"));
    }

    #[test]
    fn detects_raw_filename_titles_without_false_positives() {
        assert!(looks_like_raw_filename_title("Mojin.The.Worm.Valley"));
        assert!(looks_like_raw_filename_title("Attack.on.Titan.THE.LAST.ATTACK"));
        assert!(looks_like_raw_filename_title("Demon.Slayer.the.Movie"));
        assert!(looks_like_raw_filename_title("Jujutsu.Kaisen.0.The.Movie"));
        assert!(looks_like_raw_filename_title("哪吒Nezha.Birth.of.the.Demon.Child"));
        assert!(looks_like_raw_filename_title("Mojin_The_Worm_Valley_2018"));
        assert!(looks_like_raw_filename_title("Movie 1080p WEB-DL"));
        assert!(looks_like_raw_filename_title("Film.mkv"));

        assert!(!looks_like_raw_filename_title("Mr. & Mrs. Smith"));
        assert!(!looks_like_raw_filename_title("Dr. Strangelove"));
        assert!(!looks_like_raw_filename_title("S.H.I.E.L.D."));
        assert!(!looks_like_raw_filename_title("Ne Zha 2"));
        assert!(!looks_like_raw_filename_title("封神第一部：朝歌风云"));
        assert!(!looks_like_raw_filename_title("云南虫谷"));
        assert!(!looks_like_raw_filename_title("这...是怎么回事"));
        assert!(!looks_like_raw_filename_title("Wait...What"));

        assert!(is_filename_like_title("Dune.2021", "Dune.2021"));
        assert!(!is_filename_like_title("沙丘", "Dune.2021"));
    }
}
