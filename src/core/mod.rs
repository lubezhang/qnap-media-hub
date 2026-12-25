pub mod dict;
pub mod events;
pub mod gdm;
pub mod log_capture;
pub mod net_guard;
pub mod nfo;
pub mod nfo_writer;
pub mod parser;
pub mod plex_agent;
pub mod plexignore;
pub mod plexmatch;
pub mod probe;
pub mod progress_sync;
pub mod public_meta;
pub mod scanner;
pub mod scheduler;
pub mod subtitle_batch;
pub mod subtitle_pack;
pub mod subtitles;
pub mod tmdb;
pub mod updater;
pub mod watcher;
pub mod webhook;

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 基于人物头像源 URL 或 TMDB `profile_path` 生成稳定的缓存键（`p_<16hex>`）
pub fn person_avatar_key(source_url_or_path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source_url_or_path.trim().as_bytes());
    let digest = hasher.finalize();
    let hex_full = hex::encode(digest);
    format!("p_{}", &hex_full[..16])
}

/// 依据图片字节魔数推断扩展名，默认 `jpg`
pub fn detect_image_ext(bytes: &[u8]) -> &'static str {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::WebP) => "webp",
        _ => "jpg",
    }
}

/// 校验人物头像文件名是否安全（仅允许 `[A-Za-z0-9._-]`，长度 1..=128，禁止路径穿越）
pub fn is_safe_person_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 128
        && !filename.contains('/')
        && !filename.contains('\\')
        && !filename.contains("..")
        && filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 在 `${images_dir}/people/` 中查找已缓存的人物头像文件，返回 `(磁盘路径, 访问 URL)`
pub fn find_cached_person_avatar(images_dir: &Path, stem: &str) -> Option<(PathBuf, String)> {
    let dir = images_dir.join("people");
    for ext in ["jpg", "png", "webp"] {
        let name = format!("{stem}.{ext}");
        let path = dir.join(&name);
        if path.is_file() {
            return Some((path, format!("/Images/People/{name}")));
        }
    }
    None
}

/// 将人物头像字节写入 `${images_dir}/people/{key}.{ext}`，返回 `/Images/People/{key}.{ext}`
pub fn save_person_avatar(images_dir: &Path, key: &str, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let ext = detect_image_ext(bytes);
    let dir = images_dir.join("people");
    std::fs::create_dir_all(&dir).ok()?;
    let filename = format!("{key}.{ext}");
    let dst = dir.join(&filename);
    std::fs::write(&dst, bytes).ok()?;
    Some(format!("/Images/People/{filename}"))
}
