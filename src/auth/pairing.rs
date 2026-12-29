use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::config::AppPaths;
use crate::db::Database;

/// 去除易混淆字符（0/O/1/I）的 32 字符字母数字表，8 位熵值 = 40 bits（约 1.1 万亿组合）。
const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingVerifyError {
    AlreadyCompleted,
    RateLimited,
    InvalidCode { remaining_attempts: u32 },
}

struct PairingInner {
    code_sha256: Option<[u8; 32]>,
    startup_notice_code: Option<String>,
    pairing_file: PathBuf,
    failures: u32,
    window_started: Option<Instant>,
}

/// 首次安装一次性管理员初始化配对码管理器。
#[derive(Clone)]
pub struct PairingManager {
    inner: Arc<Mutex<PairingInner>>,
}

impl PairingManager {
    const WINDOW: Duration = Duration::from_secs(600);
    const MAX_FAILURES: u32 = 5;

    /// 启动时根据数据库是否已存在管理员决定是否生成新配对码。
    /// - 若已存在管理员：不生成配对码，并自动清理残留的 `pairing-code.txt`。
    /// - 若不存在管理员：每次服务启动刷新生成一次性配对码并写入 `0600` 权限的 `pairing-code.txt`。
    pub fn init(db: &Database, paths: &AppPaths) -> Self {
        let pairing_file = paths.pairing_code_path.clone();
        let has_admin = db.has_admin_user().unwrap_or(false);
        if has_admin {
            let _ = fs::remove_file(&pairing_file);
            return Self {
                inner: Arc::new(Mutex::new(PairingInner {
                    code_sha256: None,
                    startup_notice_code: None,
                    pairing_file,
                    failures: 0,
                    window_started: None,
                })),
            };
        }

        let code = generate_pairing_code();
        let digest = sha256_normalized(&code);
        if let Err(e) = write_pairing_file(&pairing_file, &code) {
            tracing::warn!(
                path = %pairing_file.display(),
                error = %e,
                "写入初始化配对码文件失败"
            );
        }

        Self {
            inner: Arc::new(Mutex::new(PairingInner {
                code_sha256: Some(digest),
                startup_notice_code: Some(code),
                pairing_file,
                failures: 0,
                window_started: None,
            })),
        }
    }

    /// 检查系统是否仍需通过配对码完成初始管理员设置。
    pub fn needs_setup(&self, db: &Database) -> bool {
        if db.has_admin_user().unwrap_or(false) {
            self.mark_completed();
            return false;
        }
        true
    }

    /// 取出一次性启动通知配对码（供 `main.rs` 输出至本地终端与 QTS 系统通知，取后即从内存擦除明文）。
    pub fn take_startup_notice(&self) -> Option<String> {
        let Ok(mut guard) = self.inner.lock() else {
            return None;
        };
        guard.startup_notice_code.take()
    }

    /// 校验用户输入的配对码（忽略大小写、空格与 `-`，常量时间哈希比对，含 10 分钟 5 次防爆破限流）。
    /// 注意：校验通过本身不销毁配对码，待数据库原子创建管理员成功后调用 `mark_completed()` 销毁，
    /// 以便用户在密码格式校验未通过时立即修正密码重试。
    pub fn verify_code(&self, candidate: &str) -> Result<(), PairingVerifyError> {
        let Ok(mut guard) = self.inner.lock() else {
            return Err(PairingVerifyError::RateLimited);
        };
        let Some(expected) = guard.code_sha256 else {
            return Err(PairingVerifyError::AlreadyCompleted);
        };

        let now = Instant::now();
        if let Some(started) = guard.window_started {
            if now.duration_since(started) >= Self::WINDOW {
                guard.failures = 0;
                guard.window_started = None;
            } else if guard.failures >= Self::MAX_FAILURES {
                return Err(PairingVerifyError::RateLimited);
            }
        }

        let actual = sha256_normalized(candidate);
        let mut diff = 0u8;
        for (a, b) in expected.iter().zip(actual.iter()) {
            diff |= a ^ b;
        }
        if diff == 0 {
            return Ok(());
        }

        if guard.window_started.is_none() {
            guard.window_started = Some(now);
            guard.failures = 1;
        } else {
            guard.failures = guard.failures.saturating_add(1);
        }
        let remaining = Self::MAX_FAILURES.saturating_sub(guard.failures);
        Err(PairingVerifyError::InvalidCode {
            remaining_attempts: remaining,
        })
    }

    /// 配对初始化成功后立即清除内存摘要并销毁磁盘上的 `pairing-code.txt`。
    pub fn mark_completed(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.code_sha256 = None;
            guard.startup_notice_code = None;
            guard.failures = 0;
            guard.window_started = None;
            let _ = fs::remove_file(&guard.pairing_file);
        }
    }
}

/// 生成形如 `XXXX-XXXX` 的高熵无歧义配对码。
pub fn generate_pairing_code() -> String {
    let mut raw = [0u8; 8];
    OsRng.fill_bytes(&mut raw);
    let mut out = String::with_capacity(9);
    for (idx, b) in raw.iter().enumerate() {
        if idx == 4 {
            out.push('-');
        }
        let ch = PAIRING_ALPHABET[(b & 0x1f) as usize] as char;
        out.push(ch);
    }
    out
}

/// 规范化配对码：剔除空白字符与 `-` 连字符并转为大写。
pub fn normalize_pairing_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// 从 `pairing-code.txt` 内容中解析 `PAIRING_CODE=...` 字段（供测试或运维工具读取）。
pub fn parse_pairing_code_file(contents: &str) -> Option<String> {
    for line in contents.lines() {
        if let Some(rest) = line.trim().strip_prefix("PAIRING_CODE=") {
            let code = rest.trim();
            if !code.is_empty() {
                return Some(code.to_string());
            }
        }
    }
    None
}

fn sha256_normalized(raw: &str) -> [u8; 32] {
    let norm = normalize_pairing_code(raw);
    let mut hasher = Sha256::new();
    hasher.update(norm.as_bytes());
    hasher.finalize().into()
}

fn write_pairing_file(path: &Path, code: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("txt.tmp");
    let content = format!(
        "QnapMediaHub 首次启动管理员初始化配对码\n\
         PAIRING_CODE={code}\n\n\
         请在浏览器打开 QnapMediaHub 管理控制台，输入上方配对码并设置管理员账号与密码。\n\
         完成初始化后本文件将自动销毁；若未完成初始化重启服务，配对码将自动重新生成。\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = fs::remove_file(&tmp_path);
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    #[cfg(not(unix))]
    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, path)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn generates_unambiguous_formatted_code_and_verifies_flexibly() {
        for _ in 0..32 {
            let code = generate_pairing_code();
            assert_eq!(code.len(), 9);
            assert_eq!(&code[4..5], "-");
            for ch in code.chars() {
                if ch != '-' {
                    assert!(PAIRING_ALPHABET.contains(&(ch as u8)));
                    assert!(!matches!(ch, '0' | 'O' | '1' | 'I'));
                }
            }
        }
    }

    #[test]
    fn pairing_lifecycle_permissions_rate_limit_and_restart_refresh() {
        let tmp = TempDir::new().unwrap();
        let paths = AppPaths::from_data_dir(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let db = Database::open(&paths.db_path).unwrap();

        let pm1 = PairingManager::init(&db, &paths);
        assert!(pm1.needs_setup(&db));
        let notice1 = pm1.take_startup_notice().expect("startup code");
        assert!(pm1.take_startup_notice().is_none(), "notice only taken once");

        let file_text = fs::read_to_string(&paths.pairing_code_path).unwrap();
        let file_code = parse_pairing_code_file(&file_text).unwrap();
        assert_eq!(file_code, notice1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&paths.pairing_code_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 大小写与无连字符均应校验通过
        let lower_compact = notice1.replace('-', "").to_ascii_lowercase();
        assert_eq!(pm1.verify_code(&lower_compact), Ok(()));

        // 连续 5 次错误触发限流
        for expected_rem in (0..5).rev() {
            assert_eq!(
                pm1.verify_code("WRNG-CODE"),
                Err(PairingVerifyError::InvalidCode {
                    remaining_attempts: expected_rem
                })
            );
        }
        assert_eq!(
            pm1.verify_code(&notice1),
            Err(PairingVerifyError::RateLimited)
        );

        // 模拟未完成配对重启服务：刷新生成新配对码
        let pm2 = PairingManager::init(&db, &paths);
        let notice2 = pm2.take_startup_notice().unwrap();
        assert_ne!(notice1, notice2);
        assert_eq!(pm2.verify_code(&notice2), Ok(()));

        // 完成初始化后销毁文件且状态切为已完成
        db.create_user("admin", "StrongPass123", true).unwrap();
        pm2.mark_completed();
        assert!(!paths.pairing_code_path.exists());
        assert!(!pm2.needs_setup(&db));
        assert_eq!(
            pm2.verify_code(&notice2),
            Err(PairingVerifyError::AlreadyCompleted)
        );
    }
}
