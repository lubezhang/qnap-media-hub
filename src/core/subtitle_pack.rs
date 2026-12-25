use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use encoding_rs::{BIG5, GB18030, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zip::ZipArchive;

use crate::core::dict::normalize_subtitle_lang;
use crate::core::parser::extract_subtitle_episode_key;
use crate::core::subtitle_batch::SubtitleTargetFile;
use crate::db::{Database, ExternalSubtitleRecord, MediaFileRecord};

pub const MAX_SUBTITLE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_PACK_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_PACK_FILES: usize = 500;
pub const MAX_PACK_TOTAL_UNCOMPRESSED: u64 = 80 * 1024 * 1024;
const PACK_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackSubtitleEntry {
    pub entry_index: usize,
    pub rel_path: String,
    pub filename: String,
    pub format: String,
    pub size: u64,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub is_special: bool,
    pub language: String,
    pub is_forced: bool,
    pub is_bilingual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackMatchSuggestion {
    pub item_id: String,
    pub file_id: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub title: String,
    pub video_filename: String,
    pub has_embedded_zh: bool,
    pub has_external_zh: bool,
    pub matched_entry_index: Option<usize>,
    pub matched_rel_path: Option<String>,
    pub matched_language: Option<String>,
    pub matched_format: Option<String>,
    pub match_reason: String,
    pub confidence: f32,
}

#[derive(Debug, Clone)]
struct CachedPack {
    zip_path: PathBuf,
    entries: Vec<PackSubtitleEntry>,
    target_item_id: String,
    created_at: Instant,
}

/// 字幕压缩包暂存缓存（文件严格落盘 `${DATA_DIR}/tmp/subpacks/`，TTL 30 分钟自动清理）。
#[derive(Clone, Default)]
pub struct SubtitlePackCache {
    inner: Arc<Mutex<std::collections::HashMap<String, CachedPack>>>,
}

impl SubtitlePackCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store(
        &self,
        tmp_dir: &Path,
        target_item_id: &str,
        zip_bytes: &[u8],
    ) -> Result<(String, Vec<PackSubtitleEntry>), String> {
        let entries = parse_zip_entries_from_bytes(zip_bytes)?;
        if entries.is_empty() {
            return Err("压缩包内未找到有效的字幕文件（支持 .srt / .ass / .ssa / .vtt / .sub）".into());
        }
        let pack_dir = tmp_dir.join("subpacks");
        fs::create_dir_all(&pack_dir)
            .map_err(|e| format!("创建字幕包暂存目录失败: {e}"))?;
        self.cleanup_expired(&pack_dir);

        let pack_id = Uuid::new_v4().to_string();
        let zip_path = pack_dir.join(format!("{pack_id}.zip"));
        fs::write(&zip_path, zip_bytes)
            .map_err(|e| format!("写入暂存字幕包失败: {e}"))?;

        if let Ok(mut map) = self.inner.lock() {
            const MAX_CACHED_PACKS: usize = 16;
            while map.len() >= MAX_CACHED_PACKS {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                {
                    if let Some(old) = map.remove(&oldest_key) {
                        let _ = fs::remove_file(old.zip_path);
                    }
                } else {
                    break;
                }
            }
            map.insert(
                pack_id.clone(),
                CachedPack {
                    zip_path,
                    entries: entries.clone(),
                    target_item_id: target_item_id.to_string(),
                    created_at: Instant::now(),
                },
            );
        }
        Ok((pack_id, entries))
    }

    pub fn get(
        &self,
        pack_id: &str,
        expected_target_item_id: &str,
    ) -> Result<(PathBuf, Vec<PackSubtitleEntry>), String> {
        let mut map = self.inner.lock().map_err(|_| "字幕包缓存锁异常".to_string())?;
        let Some(entry) = map.get(pack_id) else {
            return Err("暂存字幕包不存在或已过期，请重新上传".into());
        };
        if Instant::now().duration_since(entry.created_at) >= PACK_TTL {
            let path = entry.zip_path.clone();
            map.remove(pack_id);
            let _ = fs::remove_file(path);
            return Err("暂存字幕包已过期，请重新上传".into());
        }
        if entry.target_item_id != expected_target_item_id {
            return Err("字幕包与当前媒体条目不匹配".into());
        }
        if !entry.zip_path.is_file() {
            map.remove(pack_id);
            return Err("暂存字幕包文件已失效，请重新上传".into());
        }
        Ok((entry.zip_path.clone(), entry.entries.clone()))
    }

    pub fn remove(&self, pack_id: &str) {
        if let Ok(mut map) = self.inner.lock() {
            if let Some(entry) = map.remove(pack_id) {
                let _ = fs::remove_file(entry.zip_path);
            }
        }
    }

    fn cleanup_expired(&self, pack_dir: &Path) {
        let mut expired_paths = Vec::new();
        if let Ok(mut map) = self.inner.lock() {
            let now = Instant::now();
            map.retain(|_, v| {
                let keep = now.duration_since(v.created_at) < PACK_TTL;
                if !keep {
                    expired_paths.push(v.zip_path.clone());
                }
                keep
            });
        }
        for p in expired_paths {
            let _ = fs::remove_file(p);
        }
        // 清理磁盘上超过 TTL 的孤立临时包（例如进程重启后遗留）
        if let Ok(rd) = fs::read_dir(pack_dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if !p.is_file() {
                    continue;
                }
                if let Ok(meta) = ent.metadata() {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = modified.elapsed() {
                            if age >= PACK_TTL {
                                let _ = fs::remove_file(p);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 校验字幕字节非空、非 HTML 错误页，并将常见中文/Unicode 编码统一转换为无 BOM UTF-8。
pub fn normalize_subtitle_bytes(bytes: &[u8], ext: &str) -> Result<Vec<u8>, String> {
    normalize_subtitle_bytes_with_hint(bytes, ext, None)
}

fn cjk_decode_penalty(s: &str) -> usize {
    let mut penalty = 0usize;
    for ch in s.chars() {
        let code = ch as u32;
        if ch == '\u{FFFD}' {
            penalty += 12;
        } else if (0xE000..=0xF8FF).contains(&code) {
            // Unicode 私用区：典型 GB18030 误解 Big5 产生的字符
            penalty += 8;
        } else if (0x3400..=0x4DBF).contains(&code) || (0x20000..=0x2FFFF).contains(&code) {
            penalty += 3;
        }
    }
    penalty
}

/// 结合可选语言提示（如 `zh-TW` / `big5`）校验并统一转换为无 BOM UTF-8。
pub fn normalize_subtitle_bytes_with_hint(
    bytes: &[u8],
    ext: &str,
    lang_hint: Option<&str>,
) -> Result<Vec<u8>, String> {
    if bytes.is_empty() {
        return Err("字幕内容为空".into());
    }
    if bytes.len() > MAX_SUBTITLE_BYTES {
        return Err("字幕文件超过 10MB 上限".into());
    }

    let ext_lower = ext.to_ascii_lowercase();
    if ext_lower == "sub" {
        // VobSub `.sub` 可能为二进制流，直接原样返回
        return Ok(bytes.to_vec());
    }

    // 拦截明显的 HTML 错误页 / 防盗链页 / 验证码页
    let sample_len = bytes.len().min(512);
    let sample = String::from_utf8_lossy(&bytes[..sample_len]).to_ascii_lowercase();
    let trimmed = sample.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.starts_with("<!doctype html")
        || trimmed.starts_with("<html")
        || (sample.contains("<head") && sample.contains("<body"))
    {
        return Err("下载到的内容是 HTML 网页而非有效字幕文件".into());
    }

    // 1. UTF-8 BOM
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = std::str::from_utf8(rest) {
            return Ok(s.as_bytes().to_vec());
        }
    }
    // 2. 合法无 BOM UTF-8
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.as_bytes().to_vec());
    }
    // 3. UTF-16LE / UTF-16BE BOM
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(rest);
        return Ok(cow.into_owned().into_bytes());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(rest);
        return Ok(cow.into_owned().into_bytes());
    }
    // 4. 在 GB18030 与 BIG5 之间按语言提示 + 解码质量评分择优（避免 GB18030 把 Big5 误解为私用区字符）
    let hint_lower = lang_hint.unwrap_or("").to_ascii_lowercase();
    let prefer_big5 = hint_lower.contains("tw")
        || hint_lower.contains("hk")
        || hint_lower.contains("hant")
        || hint_lower.contains("big5")
        || hint_lower.contains("cht");
    let (gb_cow, _, gb_had_errors) = GB18030.decode(bytes);
    let (big5_cow, _, big5_had_errors) = BIG5.decode(bytes);
    if prefer_big5 && !big5_had_errors {
        return Ok(big5_cow.into_owned().into_bytes());
    }
    let gb_penalty = cjk_decode_penalty(&gb_cow) + usize::from(gb_had_errors) * 10;
    let big5_penalty = cjk_decode_penalty(&big5_cow) + usize::from(big5_had_errors) * 10;
    if big5_penalty < gb_penalty {
        Ok(big5_cow.into_owned().into_bytes())
    } else {
        Ok(gb_cow.into_owned().into_bytes())
    }
}

fn decode_zip_entry_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let (cow, _, _) = GB18030.decode(raw);
    cow.into_owned()
}

fn is_safe_zip_rel_path(rel_path: &str) -> bool {
    if rel_path.is_empty() || rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return false;
    }
    if rel_path.contains('\0') {
        return false;
    }
    let normalized = rel_path.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        return false;
    }
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("__macosx/") || lower.contains("/__macosx/") || lower.ends_with(".ds_store")
    {
        return false;
    }
    true
}

fn is_supported_sub_ext(ext: &str) -> bool {
    matches!(ext, "srt" | "ass" | "ssa" | "vtt" | "sub")
}

/// 从内存 ZIP 字节解析全部安全有效的字幕条目（同时供在线 Assrt 季包和手工上传包复用）。
pub fn parse_zip_entries_from_bytes(zip_bytes: &[u8]) -> Result<Vec<PackSubtitleEntry>, String> {
    if zip_bytes.is_empty() {
        return Err("字幕包文件为空".into());
    }
    if zip_bytes.len() > MAX_PACK_UPLOAD_BYTES {
        return Err("字幕包超过 50MB 上限".into());
    }
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive =
        ZipArchive::new(cursor).map_err(|e| format!("无法解析 ZIP 压缩包（仅支持标准 .zip）: {e}"))?;
    collect_archive_entries(&mut archive)
}

/// 从磁盘 ZIP 文件按索引安全读取单条字幕原始字节（含大小上限保护）。
pub fn extract_pack_entry_bytes(
    zip_path: &Path,
    entry_index: usize,
) -> Result<(Vec<u8>, PackSubtitleEntry), String> {
    let file = File::open(zip_path).map_err(|e| format!("打开暂存字幕包失败: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("打开 ZIP 压缩包失败: {e}"))?;
    extract_entry_from_archive(&mut archive, entry_index)
}

/// 从内存 ZIP 字节按索引安全读取单条字幕原始字节。
pub fn extract_zip_entry_bytes_from_mem(
    zip_bytes: &[u8],
    entry_index: usize,
) -> Result<(Vec<u8>, PackSubtitleEntry), String> {
    let cursor = std::io::Cursor::new(zip_bytes);
    let mut archive =
        ZipArchive::new(cursor).map_err(|e| format!("解析 ZIP 压缩包失败: {e}"))?;
    extract_entry_from_archive(&mut archive, entry_index)
}

fn collect_archive_entries<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<Vec<PackSubtitleEntry>, String> {
    let total_entries = archive.len();
    if total_entries > MAX_PACK_FILES {
        return Err(format!("压缩包条目数过多（{total_entries} > {MAX_PACK_FILES}）"));
    }
    let mut total_uncompressed: u64 = 0;
    let mut out = Vec::new();
    for i in 0..total_entries {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let rel_path = decode_zip_entry_name(entry.name_raw()).replace('\\', "/");
        if !is_safe_zip_rel_path(&rel_path) {
            continue;
        }
        let filename = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
        let ext = Path::new(&filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !is_supported_sub_ext(&ext) {
            continue;
        }
        let size = entry.size();
        if size == 0 || size > MAX_SUBTITLE_BYTES as u64 {
            continue;
        }
        total_uncompressed = total_uncompressed.saturating_add(size);
        if total_uncompressed > MAX_PACK_TOTAL_UNCOMPRESSED {
            return Err("压缩包解压总大小超过 80MB 安全上限".into());
        }
        let key = extract_subtitle_episode_key(&rel_path);
        out.push(PackSubtitleEntry {
            entry_index: i,
            rel_path,
            filename,
            format: key.format,
            size,
            season: key.season,
            episode: key.episode,
            is_special: key.is_special,
            language: key.language,
            is_forced: key.is_forced,
            is_bilingual: key.is_bilingual,
        });
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

fn extract_entry_from_archive<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    entry_index: usize,
) -> Result<(Vec<u8>, PackSubtitleEntry), String> {
    let mut entry = archive
        .by_index(entry_index)
        .map_err(|e| format!("读取压缩包条目失败: {e}"))?;
    if entry.is_dir() {
        return Err("目标条目是目录而非字幕文件".into());
    }
    let rel_path = decode_zip_entry_name(entry.name_raw()).replace('\\', "/");
    if !is_safe_zip_rel_path(&rel_path) {
        return Err("非法压缩包条目路径".into());
    }
    let filename = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
    let ext = Path::new(&filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !is_supported_sub_ext(&ext) {
        return Err("不支持的字幕格式".into());
    }
    let mut buf = Vec::new();
    let mut limited = (&mut entry).take((MAX_SUBTITLE_BYTES as u64) + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("解压字幕条目失败: {e}"))?;
    if buf.is_empty() || buf.len() > MAX_SUBTITLE_BYTES {
        return Err("解压后的字幕为空或超过 10MB 上限".into());
    }
    let key = extract_subtitle_episode_key(&rel_path);
    let meta = PackSubtitleEntry {
        entry_index,
        rel_path,
        filename,
        format: key.format,
        size: buf.len() as u64,
        season: key.season,
        episode: key.episode,
        is_special: key.is_special,
        language: key.language,
        is_forced: key.is_forced,
        is_bilingual: key.is_bilingual,
    };
    Ok((buf, meta))
}

fn score_entry_preference(entry: &PackSubtitleEntry, target_lang: &str, prefer_ass: bool) -> f32 {
    let mut score = 0.0f32;
    let norm_target = normalize_subtitle_lang(target_lang);
    let norm_entry = normalize_subtitle_lang(&entry.language);

    if norm_target == "all" {
        if norm_entry == "zh-CN" {
            score += 40.0;
        } else if norm_entry == "zh-TW" {
            score += 34.0;
        } else if norm_entry == "und" {
            score += 18.0;
        }
    } else if norm_entry == norm_target {
        score += 50.0;
    } else if (norm_target == "zh-CN" && norm_entry == "zh-TW")
        || (norm_target == "zh-TW" && norm_entry == "zh-CN")
    {
        score += 30.0;
    } else if norm_entry == "und" {
        score += 15.0;
    } else {
        score -= 20.0;
    }

    if entry.is_bilingual {
        score += 10.0;
    }

    match entry.format.as_str() {
        "ass" | "ssa" => score += if prefer_ass { 14.0 } else { 4.0 },
        "srt" => score += if prefer_ass { 6.0 } else { 12.0 },
        "vtt" => score += 4.0,
        _ => score += 1.0,
    }

    if entry.is_forced {
        score -= 18.0;
    }
    score
}

/// 将字幕包条目智能匹配到目标文件列表（支持 Series、Season、Movie、Episode）。
pub fn match_pack_entries_to_targets(
    entries: &[PackSubtitleEntry],
    targets: &[SubtitleTargetFile],
    target_lang: &str,
    prefer_ass: bool,
    is_movie_target: bool,
) -> Vec<PackMatchSuggestion> {
    let unique_seasons: HashSet<i32> = targets.iter().filter_map(|t| t.season_number).collect();
    let single_season_mode = unique_seasons.len() <= 1;

    targets
        .iter()
        .map(|target| {
            let mut best: Option<(&PackSubtitleEntry, f32, String)> = None;

            if is_movie_target || (targets.len() == 1 && target.episode_number.is_none()) {
                for ent in entries {
                    let s = score_entry_preference(ent, target_lang, prefer_ass);
                    if best.as_ref().map(|b| s > b.1).unwrap_or(true) {
                        best = Some((ent, s, "影片最佳匹配".to_string()));
                    }
                }
            } else if let Some(ep_num) = target.episode_number {
                let s_num = target.season_number;
                for ent in entries {
                    if let Some(e_ep) = ent.episode {
                        if e_ep != ep_num {
                            continue;
                        }
                        let (match_bonus, reason) = match (s_num, ent.season) {
                            (Some(ts), Some(es)) if ts == es => (
                                100.0,
                                format!("S{ts:02}E{ep_num:02} 精确匹配"),
                            ),
                            (Some(0), None) if ent.is_special => (
                                95.0,
                                format!("特典 E{ep_num:02} 匹配"),
                            ),
                            (Some(ts), None) if ts > 0 && !ent.is_special => {
                                if single_season_mode {
                                    (85.0, format!("第 {ep_num:02} 集匹配"))
                                } else {
                                    (65.0, format!("按集号 E{ep_num:02} 匹配"))
                                }
                            }
                            (Some(_), Some(_)) => continue, // 明确不同季，防止跨季错配
                            (None, Some(_)) | (None, None) => {
                                (80.0, format!("第 {ep_num:02} 集匹配"))
                            }
                            _ => continue,
                        };
                        let total = match_bonus + score_entry_preference(ent, target_lang, prefer_ass);
                        if best.as_ref().map(|b| total > b.1).unwrap_or(true) {
                            best = Some((ent, total, reason));
                        }
                    }
                }
            }

            if let Some((ent, conf, reason)) = best {
                PackMatchSuggestion {
                    item_id: target.item_id.clone(),
                    file_id: target.file_id.clone(),
                    season_number: target.season_number,
                    episode_number: target.episode_number,
                    title: target.title.clone(),
                    video_filename: target.video_filename.clone(),
                    has_embedded_zh: target.has_embedded_zh,
                    has_external_zh: target.has_external_zh,
                    matched_entry_index: Some(ent.entry_index),
                    matched_rel_path: Some(ent.rel_path.clone()),
                    matched_language: Some(ent.language.clone()),
                    matched_format: Some(ent.format.clone()),
                    match_reason: reason,
                    confidence: conf,
                }
            } else {
                PackMatchSuggestion {
                    item_id: target.item_id.clone(),
                    file_id: target.file_id.clone(),
                    season_number: target.season_number,
                    episode_number: target.episode_number,
                    title: target.title.clone(),
                    video_filename: target.video_filename.clone(),
                    has_embedded_zh: target.has_embedded_zh,
                    has_external_zh: target.has_external_zh,
                    matched_entry_index: None,
                    matched_rel_path: None,
                    matched_language: None,
                    matched_format: None,
                    match_reason: "未找到对应集号".to_string(),
                    confidence: 0.0,
                }
            }
        })
        .collect()
}

pub fn is_path_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return true;
    }
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if roots.is_empty() {
        return false;
    }
    roots.iter().any(|r| {
        let rc = fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf());
        canon.starts_with(&rc)
    })
}

fn file_size_and_mtime_ms(path: &Path) -> (i64, i64) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0);
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    (meta.len() as i64, mtime_ms)
}

/// 统一落盘并关联外挂字幕（含根目录边界检查、HTML 拦截与 UTF-8 转码、默认轨道偏好更新）。
#[allow(clippy::too_many_arguments)]
pub fn save_and_attach_subtitle(
    db: &Database,
    roots: &[PathBuf],
    user_id: Option<&str>,
    file: &MediaFileRecord,
    raw_bytes: &[u8],
    ext: &str,
    lang: &str,
    title: &str,
    is_forced: bool,
    set_default: bool,
    overwrite_existing: bool,
) -> Result<ExternalSubtitleRecord, String> {
    let ext_lower = ext.to_ascii_lowercase();
    if !is_supported_sub_ext(&ext_lower) {
        return Err(format!("不支持的字幕格式: {ext}"));
    }
    let norm_bytes = normalize_subtitle_bytes_with_hint(raw_bytes, &ext_lower, Some(lang))?;

    let video_path = Path::new(&file.path);
    let Some(video_dir) = video_path.parent() else {
        return Err("无法定位视频所在目录".into());
    };
    if !is_path_within_roots(video_dir, roots) {
        return Err("视频目录不在媒体库允许范围内".into());
    }

    let video_stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let norm_lang = normalize_subtitle_lang(lang);
    let lang_part = if norm_lang == "und" || norm_lang == "all" {
        "zh-CN".to_string()
    } else {
        norm_lang
    };
    let forced_part = if is_forced { ".forced" } else { "" };

    let mut dest = video_dir.join(format!("{video_stem}.{lang_part}{forced_part}.{ext_lower}"));
    if dest.exists() && !overwrite_existing {
        let ts = chrono::Utc::now().timestamp();
        dest = video_dir.join(format!(
            "{video_stem}.{lang_part}{forced_part}.{ts}.{ext_lower}"
        ));
    }

    if dest.exists() {
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() {
                return Err("出于安全考虑，拒绝覆盖符号链接目标路径".into());
            }
        }
    }
    fs::write(&dest, &norm_bytes).map_err(|e| format!("保存字幕文件失败: {e}"))?;
    let (size, mtime_ms) = file_size_and_mtime_ms(&dest);
    let dest_str = dest.to_string_lossy().to_string();

    // 若覆盖同名文件且 DB 中已有完全相同路径记录，直接更新它，避免重复记录
    let created = if overwrite_existing {
        let existing = db
            .list_subtitles_for_file(&file.id)
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.path == dest_str);
        if let Some(ex) = existing {
            let _ = db.delete_external_subtitle(&file.id, ex.sub_index);
        }
        let rec = ExternalSubtitleRecord {
            sub_index: 0,
            path: dest_str,
            format: ext_lower,
            language: Some(lang_part),
            title: Some(title.to_string()),
            is_forced,
            is_default: set_default,
            size,
            mtime_ms,
        };
        db.insert_external_subtitle(&file.id, &rec)?
    } else {
        let rec = ExternalSubtitleRecord {
            sub_index: 0,
            path: dest_str,
            format: ext_lower,
            language: Some(lang_part),
            title: Some(title.to_string()),
            is_forced,
            is_default: set_default,
            size,
            mtime_ms,
        };
        db.insert_external_subtitle(&file.id, &rec)?
    };

    if set_default {
        if let Some(uid) = user_id {
            let key = format!("ext:{}", created.sub_index);
            let _ = db.set_stream_pref(uid, &file.id, None, Some(&key));
        }
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn make_zip(files: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut patches: Vec<(String, Vec<u8>)> = Vec::new();
        {
            let mut zw = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            for (idx, (name, data)) in files.iter().enumerate() {
                if let Ok(utf8_name) = std::str::from_utf8(name) {
                    let _ = zw.start_file(utf8_name, opts);
                    let _ = zw.write_all(data);
                } else {
                    // 无 unsafe 构造非 UTF-8 编码文件名 ZIP：先用等长 ASCII 占位，结束后在缓冲区原地替换字节
                    let placeholder = format!("P{:0width$}", idx, width = name.len().saturating_sub(1));
                    let _ = zw.start_file(&placeholder, opts);
                    let _ = zw.write_all(data);
                    patches.push((placeholder, name.to_vec()));
                }
            }
            zw.finish().unwrap();
        }
        let mut buf = cursor.into_inner();
        for (placeholder, raw) in patches {
            let needle = placeholder.as_bytes();
            let mut pos = 0;
            while pos + needle.len() <= buf.len() {
                if &buf[pos..pos + needle.len()] == needle {
                    buf[pos..pos + needle.len()].copy_from_slice(&raw);
                    pos += needle.len();
                } else {
                    pos += 1;
                }
            }
        }
        buf
    }

    #[test]
    fn normalizes_utf8_gb18030_big5_utf16_and_rejects_html() {
        let utf8 = "1\n00:00:01,000 --> 00:00:03,000\n你好世界\n";
        assert_eq!(
            String::from_utf8(normalize_subtitle_bytes(utf8.as_bytes(), "srt").unwrap()).unwrap(),
            utf8
        );

        let (gb, _, _) = GB18030.encode(utf8);
        let gb_out = normalize_subtitle_bytes(&gb, "srt").unwrap();
        assert_eq!(String::from_utf8(gb_out).unwrap(), utf8);

        let trad = "1\n00:00:01,000 --> 00:00:03,000\n繁體中文字幕測試\n";
        let (big5, _, _) = BIG5.encode(trad);
        let big5_out = normalize_subtitle_bytes(&big5, "ass").unwrap();
        assert_eq!(String::from_utf8(big5_out).unwrap(), trad);

        let mut u16le = vec![0xFF, 0xFE];
        for cu in utf8.encode_utf16() {
            u16le.extend_from_slice(&cu.to_le_bytes());
        }
        assert_eq!(
            String::from_utf8(normalize_subtitle_bytes(&u16le, "srt").unwrap()).unwrap(),
            utf8
        );

        let html = b"<!DOCTYPE html><html><head><title>403</title></head><body>Denied</body></html>";
        assert!(normalize_subtitle_bytes(html, "srt").is_err());
    }

    #[test]
    fn parses_zip_with_gbk_names_and_rejects_traversal() {
        let (gbk_name, _, _) = GB18030.encode("第一季/01.简中.ass");
        let zip_bytes = make_zip(&[
            (gbk_name.as_ref(), b"[Script Info]\nTitle: Test\n"),
            (b"../evil.srt", b"bad"),
            (b"__MACOSX/._01.ass", b"junk"),
            (b"01.en.srt", b"1\n00:00:01,000 --> 00:00:02,000\nHi\n"),
        ]);
        let entries = parse_zip_entries_from_bytes(&zip_bytes).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.rel_path.contains("01.简中.ass") && e.episode == Some(1) && e.language == "zh-CN"));
        assert!(entries.iter().any(|e| e.rel_path == "01.en.srt" && e.language == "en"));
    }

    #[test]
    fn matches_entries_preferring_zh_and_ass() {
        let entries = vec![
            PackSubtitleEntry {
                entry_index: 0,
                rel_path: "Show.S01E01.en.srt".into(),
                filename: "Show.S01E01.en.srt".into(),
                format: "srt".into(),
                size: 100,
                season: Some(1),
                episode: Some(1),
                is_special: false,
                language: "en".into(),
                is_forced: false,
                is_bilingual: false,
            },
            PackSubtitleEntry {
                entry_index: 1,
                rel_path: "Show.S01E01.chs.srt".into(),
                filename: "Show.S01E01.chs.srt".into(),
                format: "srt".into(),
                size: 100,
                season: Some(1),
                episode: Some(1),
                is_special: false,
                language: "zh-CN".into(),
                is_forced: false,
                is_bilingual: false,
            },
            PackSubtitleEntry {
                entry_index: 2,
                rel_path: "Show.S01E01.chs&jpn.ass".into(),
                filename: "Show.S01E01.chs&jpn.ass".into(),
                format: "ass".into(),
                size: 120,
                season: Some(1),
                episode: Some(1),
                is_special: false,
                language: "zh-CN".into(),
                is_forced: false,
                is_bilingual: true,
            },
        ];
        let targets = vec![SubtitleTargetFile {
            item_id: "ep1".into(),
            file_id: "f1".into(),
            series_id: Some("s1".into()),
            season_number: Some(1),
            episode_number: Some(1),
            title: "第一集".into(),
            video_path: "/media/s01e01.mkv".into(),
            video_filename: "s01e01.mkv".into(),
            has_embedded_zh: false,
            has_external_zh: false,
        }];
        let res = match_pack_entries_to_targets(&entries, &targets, "zh-CN", true, false);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].matched_entry_index, Some(2));
        assert!(res[0].match_reason.contains("S01E01"));
    }
}
