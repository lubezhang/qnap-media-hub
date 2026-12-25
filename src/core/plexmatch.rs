use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

/// 对齐 Plex 原生 `.plexmatch` 提示文件解析器。
/// 支持字段：`title`、`year`、`imdbid`、`tmdbid`、`tvdbid`、`season`，
/// 以及逐集映射：`s01e02: filename.mkv`、`e03: file.mkv`、`sp01: ova.mkv`、`ep: 03: file.mkv` 等。
#[derive(Debug, Clone, Default)]
pub struct PlexMatchHints {
    pub title: Option<String>,
    pub year: Option<i32>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub season: Option<i32>,
    /// key: 小写文件名或相对路径，value: `(Option<season>, episode)`
    pub episode_map: HashMap<String, (Option<i32>, i32)>,
}

fn re_ep_directive() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:ep\s*:\s*)?(?:(s(?P<season>[0-9]+)e|sp|e))?(?P<ep>[0-9]+)(?:-(?:s?[0-9]+e|e)?(?P<second>[0-9]+))?$",
        )
        .unwrap()
    })
}

impl PlexMatchHints {
    pub fn load_file(path: &Path) -> Option<Self> {
        if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > 2 * 1024 * 1024 {
            return None;
        }
        let content = fs::read_to_string(path).ok()?;
        Some(Self::parse_str(&content))
    }

    /// 按从父到子顺序合并多个目录下的 `.plexmatch`（子目录覆盖父目录）。
    pub fn load_merged(dirs: &[&Path]) -> Self {
        let mut merged = Self::default();
        for dir in dirs {
            let p = dir.join(".plexmatch");
            if p.is_file() {
                if let Some(child) = Self::load_file(&p) {
                    merged.merge_from(child);
                }
            }
        }
        merged
    }

    pub fn merge_from(&mut self, other: Self) {
        if other.title.is_some() {
            self.title = other.title;
        }
        if other.year.is_some() {
            self.year = other.year;
        }
        if other.imdb_id.is_some() {
            self.imdb_id = other.imdb_id;
        }
        if other.tmdb_id.is_some() {
            self.tmdb_id = other.tmdb_id;
        }
        if other.tvdb_id.is_some() {
            self.tvdb_id = other.tvdb_id;
        }
        if other.season.is_some() {
            self.season = other.season;
        }
        for (k, v) in other.episode_map {
            self.episode_map.insert(k, v);
        }
    }

    pub fn parse_str(text: &str) -> Self {
        let mut hints = Self::default();
        for raw_line in text.lines() {
            let line = raw_line.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // 处理 Plex 原生 `ep: 03: file.mkv` 双冒号写法
            if let Some(rest) = line.strip_prefix("ep:").or_else(|| line.strip_prefix("EP:")) {
                if let Some((ep_spec, target)) = rest.split_once(':') {
                    let target_key = normalize_map_key(target);
                    if !target_key.is_empty() {
                        if let Some(mapped) = parse_ep_spec(ep_spec.trim()) {
                            hints.episode_map.insert(target_key, mapped);
                        }
                    }
                    continue;
                }
            }

            let Some((raw_key, raw_val)) = line.split_once(':') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            if val.is_empty() {
                continue;
            }

            match key.as_str() {
                "title" => hints.title = Some(val.to_string()),
                "year" => hints.year = val.parse::<i32>().ok().filter(|y| (1900..=2100).contains(y)),
                "imdbid" => {
                    let norm = if val.to_ascii_lowercase().starts_with("tt") {
                        val.to_ascii_lowercase()
                    } else if val.chars().all(|c| c.is_ascii_digit()) {
                        format!("tt{val}")
                    } else {
                        val.to_string()
                    };
                    hints.imdb_id = Some(norm);
                }
                "tmdbid" => {
                    let digits: String = val.chars().filter(|c| c.is_ascii_digit()).collect();
                    if !digits.is_empty() {
                        hints.tmdb_id = Some(digits);
                    }
                }
                "tvdbid" => {
                    let digits: String = val.chars().filter(|c| c.is_ascii_digit()).collect();
                    if !digits.is_empty() {
                        hints.tvdb_id = Some(digits);
                    }
                }
                "season" => {
                    hints.season = val.parse::<i32>().ok().filter(|s| *s >= 0);
                }
                _ => {
                    // 尝试作为逐集映射指令（如 `s01e02: file.mkv`、`sp01: ova.mkv`、`e03: file.mkv`）
                    if let Some(mapped) = parse_ep_spec(&key) {
                        let target_key = normalize_map_key(val);
                        if !target_key.is_empty() {
                            hints.episode_map.insert(target_key, mapped);
                        }
                    }
                }
            }
        }
        hints
    }

    /// 根据文件完整路径或文件名查找 `.plexmatch` 中的逐集覆写。
    pub fn lookup_episode(&self, video_path: &Path) -> Option<(Option<i32>, i32)> {
        if self.episode_map.is_empty() {
            return None;
        }
        if let Some(fname) = video_path.file_name().and_then(|s| s.to_str()) {
            let k = fname.to_ascii_lowercase();
            if let Some(v) = self.episode_map.get(&k) {
                return Some(*v);
            }
        }
        let full = video_path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        for (k, v) in &self.episode_map {
            if k.contains('/') && (full.ends_with(k) || full.ends_with(&format!("/{k}"))) {
                return Some(*v);
            }
        }
        None
    }
}

fn normalize_map_key(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_ascii_lowercase()
}

fn parse_ep_spec(spec: &str) -> Option<(Option<i32>, i32)> {
    let lower = spec.trim().to_ascii_lowercase();
    let cap = re_ep_directive().captures(&lower)?;
    let ep = cap.name("ep")?.as_str().parse::<i32>().ok()?;
    let season = if lower.starts_with("sp") {
        Some(0)
    } else {
        cap.name("season")
            .and_then(|m| m.as_str().parse::<i32>().ok())
    };
    Some((season, ep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plexmatch_fields_and_episode_map() {
        let txt = r#"
# PlexMatch 示例
title: 人生切割术
year: 2022
imdbid: tt11280740
tmdbid: 95396
tvdbid: 371980
season: 1
s01e02: custom_ep2.mkv
sp01: ova_special.mkv
ep: 03: ep_three.mkv
e04: ep_four.mkv
"#;
        let h = PlexMatchHints::parse_str(txt);
        assert_eq!(h.title.as_deref(), Some("人生切割术"));
        assert_eq!(h.year, Some(2022));
        assert_eq!(h.imdb_id.as_deref(), Some("tt11280740"));
        assert_eq!(h.tmdb_id.as_deref(), Some("95396"));
        assert_eq!(h.tvdb_id.as_deref(), Some("371980"));
        assert_eq!(h.season, Some(1));
        assert_eq!(h.lookup_episode(Path::new("/tv/show/custom_ep2.mkv")), Some((Some(1), 2)));
        assert_eq!(h.lookup_episode(Path::new("/tv/show/ova_special.mkv")), Some((Some(0), 1)));
        assert_eq!(h.lookup_episode(Path::new("/tv/show/ep_three.mkv")), Some((None, 3)));
        assert_eq!(h.lookup_episode(Path::new("/tv/show/ep_four.mkv")), Some((None, 4)));
    }
}
