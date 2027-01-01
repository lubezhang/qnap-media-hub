use std::fs;
use std::path::Path;

use regex::Regex;

/// 对齐 Plex `.plexignore` 规则引擎：
/// - 忽略空行与 `#` 开头注释（`\#` 转义字面量 `#`）
/// - 不含 `/` 的模式按大小写不敏感 glob 匹配文件名
/// - 含 `/` 且非绝对路径的模式按相对路径 glob 匹配文件或子目录
#[derive(Debug, Clone, Default)]
pub struct PlexIgnoreRules {
    file_patterns: Vec<Regex>,
    rel_patterns: Vec<(String, Regex)>,
}

impl PlexIgnoreRules {
    pub fn load_for_dir(library_root: &Path, dir: &Path) -> Self {
        let mut rules = Self::default();
        let root_file = library_root.join(".plexignore");
        if root_file.is_file() {
            rules.load_file(library_root, &root_file);
        }
        if dir != library_root {
            let local_file = dir.join(".plexignore");
            if local_file.is_file() {
                rules.load_file(dir, &local_file);
            }
        }
        rules
    }

    fn load_file(&mut self, base_dir: &Path, ignore_file: &Path) {
        if fs::metadata(ignore_file).map(|m| m.len()).unwrap_or(0) > 2 * 1024 * 1024 {
            return;
        }
        let Ok(content) = fs::read_to_string(ignore_file) else {
            return;
        };
        let base_str = base_dir.to_string_lossy().replace('\\', "/");
        for raw_line in content.lines() {
            let mut line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let owned;
            if let Some(rest) = line.strip_prefix(r"\#") {
                // 还原字面 `#`，并统一走无斜杠/相对路径分类逻辑
                owned = format!("#{rest}");
                line = &owned;
            }
            let normalized = line.replace('\\', "/");
            if !normalized.contains('/') {
                if let Some(re) = glob_to_regex(&normalized) {
                    self.file_patterns.push(re);
                }
            } else if !normalized.starts_with('/') {
                let pat = normalized.trim_end_matches('/');
                if let Some(re) = glob_to_regex(pat) {
                    self.rel_patterns.push((base_str.clone(), re));
                }
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.file_patterns.is_empty() && self.rel_patterns.is_empty()
    }

    pub fn is_file_ignored(&self, path: &Path) -> bool {
        if self.is_empty() {
            return false;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if self.file_patterns.iter().any(|re| re.is_match(name)) {
                return true;
            }
        }
        self.matches_rel_pattern(path)
    }

    pub fn is_dir_ignored(&self, path: &Path) -> bool {
        if self.is_empty() {
            return false;
        }
        // 无斜杠规则（如 Extras、SpecialSubs）同时匹配目录名
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if self.file_patterns.iter().any(|re| re.is_match(name)) {
                return true;
            }
        }
        self.matches_rel_pattern(path)
    }

    fn matches_rel_pattern(&self, path: &Path) -> bool {
        if self.rel_patterns.is_empty() {
            return false;
        }
        let path_str = path.to_string_lossy().replace('\\', "/");
        for (base, re) in &self.rel_patterns {
            let prefix = base.trim_end_matches('/');
            if let Some(rel) = path_str
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('/'))
            {
                let rel_clean = rel.trim_end_matches('/');
                if re.is_match(rel_clean) {
                    return true;
                }
                // 若匹配的是祖先目录前缀，也视为忽略
                for (i, ch) in rel_clean.char_indices() {
                    if ch == '/' && re.is_match(&rel_clean[..i]) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn glob_to_regex(pattern: &str) -> Option<Regex> {
    let mut rx = String::with_capacity(pattern.len() * 2 + 8);
    rx.push_str("(?i)^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    rx.push_str(".*");
                } else {
                    rx.push_str("[^/]*");
                }
            }
            '?' => rx.push_str("[^/]"),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                rx.push('\\');
                rx.push(c);
            }
            _ => rx.push(c),
        }
    }
    rx.push('$');
    Regex::new(&rx).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_comments_escaped_hash_wildcards_and_subdirs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(
            root.join(".plexignore"),
            "# 注释行\n\n*.tmp\n\\#hash*.mkv\nPrivate/*\nSpecialSubs\n",
        )
        .unwrap();

        let rules = PlexIgnoreRules::load_for_dir(root, root);
        assert!(rules.is_file_ignored(&root.join("foo.TMP")));
        assert!(rules.is_file_ignored(&root.join("#hash_video.mkv")));
        assert!(!rules.is_file_ignored(&root.join("normal.mkv")));
        assert!(rules.is_file_ignored(&root.join("Private").join("secret.mkv")));
        assert!(!rules.is_file_ignored(&root.join("Public").join("movie.mkv")));
        assert!(rules.is_file_ignored(&root.join("SpecialSubs")));
        assert!(
            rules.is_dir_ignored(&root.join("SpecialSubs")),
            "无斜杠规则应同时匹配目录名"
        );
    }

    #[test]
    fn subdir_plexignore_merges_with_root() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let sub = root.join("Movies");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join(".plexignore"), "*.sample.mkv\n").unwrap();
        fs::write(sub.join(".plexignore"), "wip/*\n").unwrap();

        let rules = PlexIgnoreRules::load_for_dir(root, &sub);
        assert!(rules.is_file_ignored(&sub.join("a.sample.mkv")));
        assert!(rules.is_dir_ignored(&sub.join("wip").join("draft")));
        assert!(!rules.is_file_ignored(&sub.join("ok.mkv")));
    }
}
