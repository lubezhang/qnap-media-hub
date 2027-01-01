use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::ACCEPT;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::AppPaths;
use crate::core::events::EventBus;
use crate::core::scheduler;
use crate::db::{now_iso, Database};

pub const DEFAULT_GITHUB_REPO: &str = "lubezhang/qnap-media-hub";
pub const BUILD_VERSION: &str = match option_env!("QNAP_MEDIA_HUB_BUILD_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};
pub const BUILD_GIT_SHA: &str = match option_env!("QNAP_MEDIA_HUB_GIT_SHA") {
    Some(v) => v,
    None => "",
};

const GITHUB_API_DEFAULT: &str = "https://api.github.com";
const UPDATER_UA: &str = "QnapMediaHub-Updater/1.0";
pub const MAX_UPLOAD_QPKG_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QtsEnvInfo {
    pub is_qts: bool,
    pub install_path: Option<String>,
    pub installed_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub name: String,
    pub prerelease: bool,
    pub published_at: Option<String>,
    pub html_url: String,
    pub body: String,
    pub asset_name: String,
    pub asset_size: u64,
    pub asset_download_url: String,
    pub checksum_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedPackage {
    pub size: u64,
    pub sha256: String,
    pub qpkg_checksum: String,
    pub qpkg_name: Option<String>,
    pub qpkg_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedUpdateState {
    pub status: String,
    pub target_version: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub message: String,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateRuntimeState {
    phase: String,
    message: String,
    progress_percent: u8,
    downloaded_bytes: u64,
    total_bytes: u64,
    last_checked_at: Option<String>,
    latest_release: Option<UpdateReleaseInfo>,
    downloaded_file: Option<String>,
    downloaded_sha256: Option<String>,
    last_error: Option<String>,
}

impl Default for UpdateRuntimeState {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            message: String::new(),
            progress_percent: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            last_checked_at: None,
            latest_release: None,
            downloaded_file: None,
            downloaded_sha256: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatusSnapshot {
    pub current_version: String,
    pub build_version: String,
    pub git_sha: String,
    pub channel: String,
    pub github_repo: String,
    pub qts: QtsEnvInfo,
    pub update_available: bool,
    pub phase: String,
    pub message: String,
    pub progress_percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub last_checked_at: Option<String>,
    pub latest_release: Option<UpdateReleaseInfo>,
    pub downloaded_file: Option<String>,
    pub downloaded_sha256: Option<String>,
    pub last_error: Option<String>,
    pub last_install_state: Option<PersistedUpdateState>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    #[serde(default)]
    size: u64,
    browser_download_url: String,
}

#[derive(Clone)]
pub struct UpdaterManager {
    runtime: Arc<Mutex<UpdateRuntimeState>>,
    busy: Arc<AtomicBool>,
    api_base_override: Arc<Mutex<Option<String>>>,
}

impl Default for UpdaterManager {
    fn default() -> Self {
        Self::new()
    }
}

pub fn current_version() -> String {
    if let Ok(v) = std::env::var("QNAP_MEDIA_HUB_QPKG_VERSION") {
        let trimmed = v.trim();
        if !trimmed.is_empty()
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return trimmed.to_string();
        }
    }
    BUILD_VERSION.to_string()
}

pub fn is_valid_github_repo(repo: &str) -> bool {
    let trimmed = repo.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return false;
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return false;
    }
    let valid_part = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    valid_part(owner) && valid_part(name)
}

pub fn normalize_channel(channel: &str) -> &'static str {
    if channel.trim().eq_ignore_ascii_case("prerelease") {
        "prerelease"
    } else {
        "stable"
    }
}

pub fn is_safe_update_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name.ends_with(".qpkg")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn parse_version_segments(ver: &str) -> Vec<u64> {
    let cleaned = ver.trim().trim_start_matches(['v', 'V']);
    let mut parts = Vec::new();
    for seg in cleaned.split('.') {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u64>() {
            parts.push(n);
        } else {
            parts.push(0);
        }
    }
    if parts.is_empty() {
        parts.push(0);
    }
    parts
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = parse_version_segments(a);
    let pb = parse_version_segments(b);
    let max_len = pa.len().max(pb.len());
    for i in 0..max_len {
        let va = *pa.get(i).unwrap_or(&0);
        let vb = *pb.get(i).unwrap_or(&0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

pub fn parse_qpkg_version_from_filename(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".qpkg")?;
    let stem = stem.strip_suffix("_arm_64").unwrap_or(stem);
    let idx = stem.rfind('_')?;
    let ver = stem[idx + 1..].trim();
    if ver.is_empty() || !ver.chars().next()?.is_ascii_digit() {
        return None;
    }
    Some(ver.to_string())
}

pub fn parse_sha256sums(content: &str, target_filename: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let fname = parts.next()?.trim_start_matches('*');
        let base = fname.rsplit('/').next().unwrap_or(fname);
        if (fname == target_filename || base == target_filename)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn apply_github_proxy(raw_url: &str, proxy_prefix: &str) -> String {
    let p = proxy_prefix.trim();
    if p.is_empty() {
        return raw_url.to_string();
    }
    if p.starts_with("http://") || p.starts_with("https://") {
        format!("{}/{}", p.trim_end_matches('/'), raw_url)
    } else {
        raw_url.to_string()
    }
}

pub fn compute_qpkg_encrypt_checksum(size: u64) -> String {
    let val = size.saturating_mul(3589).saturating_add(1_000_000_000);
    let s = val.to_string();
    s.chars().take(10).collect()
}

pub fn verify_qpkg_file(
    path: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
) -> Result<VerifiedPackage, String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取更新包信息失败: {e}"))?;
    let actual_size = meta.len();
    if actual_size < 256 {
        return Err(format!("更新包体积异常过小 ({actual_size} 字节)"));
    }
    if let Some(sz) = expected_size {
        if sz > 0 && actual_size != sz {
            return Err(format!(
                "更新包大小不匹配：预期 {sz} 字节，实际 {actual_size} 字节"
            ));
        }
    }

    let mut file = File::open(path).map_err(|e| format!("打开更新包失败: {e}"))?;

    // 1. 检查 Shell 安装头
    let mut head = [0u8; 64];
    file.read_exact(&mut head)
        .map_err(|e| format!("读取更新包头部失败: {e}"))?;
    let head_str = String::from_utf8_lossy(&head);
    if !head_str.contains("#!/bin/sh") {
        return Err("更新包头部校验失败：缺少 #!/bin/sh 自解压脚本头".to_string());
    }

    // 2. 流式计算全文件 SHA-256
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置文件指针失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("计算 SHA-256 读取失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let sha256_hex = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha256 {
        let exp = expected.trim().to_ascii_lowercase();
        if !exp.is_empty() && sha256_hex != exp {
            return Err(format!(
                "SHA-256 校验失败：预期 {exp}，实际 {sha256_hex}"
            ));
        }
    }

    // 3. 校验 QDK2 尾部魔数与 encrypt checksum
    file.seek(SeekFrom::End(-100))
        .map_err(|e| format!("读取更新包尾部失败: {e}"))?;
    let mut tail = [0u8; 100];
    file.read_exact(&mut tail)
        .map_err(|e| format!("读取更新包尾部 100 字节失败: {e}"))?;
    if &tail[90..100] != b"QNAPQPKG  " {
        return Err(format!(
            "QPKG 尾标校验失败：预期 b\"QNAPQPKG  \"，实际 {:?}",
            &tail[90..100]
        ));
    }
    let expected_checksum = compute_qpkg_encrypt_checksum(actual_size);
    let actual_checksum = String::from_utf8_lossy(&tail[40..50]).to_string();
    if actual_checksum != expected_checksum {
        return Err(format!(
            "QPKG 尾部加密校验和不匹配：预期 {expected_checksum}，实际 {actual_checksum}"
        ));
    }

    let raw_name = String::from_utf8_lossy(&tail[60..80]).trim().to_string();
    let qpkg_name = if raw_name.is_empty() {
        None
    } else {
        Some(raw_name)
    };
    let raw_ver = String::from_utf8_lossy(&tail[80..90]).trim().to_string();
    let qpkg_version = if !raw_ver.is_empty()
        && raw_ver.chars().next().is_some_and(|c| c.is_ascii_digit())
        && raw_ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        Some(raw_ver)
    } else {
        None
    };

    Ok(VerifiedPackage {
        size: actual_size,
        sha256: sha256_hex,
        qpkg_checksum: actual_checksum,
        qpkg_name,
        qpkg_version,
    })
}

pub fn validate_uploaded_qpkg_metadata(
    filename: &str,
    verified: &VerifiedPackage,
    current_ver: &str,
    allow_downgrade: bool,
) -> Result<(String, &'static str), String> {
    let lower = filename.to_ascii_lowercase();
    let bad_arch = ["_x86_64", "_amd64", "_x86", "_arm-x41", "_arm-x31", "_arm-x19"]
        .iter()
        .any(|pat| lower.contains(pat));
    if bad_arch && !lower.contains("arm_64") && !lower.contains("aarch64") {
        return Err("更新包架构不兼容：当前仅支持 QNAP ARM64 (arm_64) 插件包".to_string());
    }

    if let Some(ref name) = verified.qpkg_name {
        if !name.eq_ignore_ascii_case("QnapMediaHub") {
            return Err(format!("更新包不属于 QnapMediaHub（包内标识：{name}）"));
        }
    }

    let fname_ver = parse_qpkg_version_from_filename(filename);
    let footer_ver = verified.qpkg_version.as_deref();
    let pkg_ver = match (footer_ver, fname_ver.as_deref()) {
        (Some(fv), Some(nv)) => {
            let consistent = compare_versions(fv, nv) == Ordering::Equal || nv.starts_with(fv);
            if !consistent {
                return Err(format!(
                    "更新包文件名版本（v{nv}）与包内声明版本（v{fv}）不一致，已拒绝安装"
                ));
            }
            if nv.starts_with(fv) && nv.len() > fv.len() {
                nv.to_string()
            } else {
                fv.to_string()
            }
        }
        (Some(fv), None) => fv.to_string(),
        (None, Some(nv)) => nv.to_string(),
        (None, None) => {
            return Err(
                "无法从更新包识别版本号，请上传标准命名的 QnapMediaHub_<版本>_arm_64.qpkg 文件"
                    .to_string(),
            );
        }
    };

    match compare_versions(&pkg_ver, current_ver) {
        Ordering::Greater => Ok((pkg_ver, "upgrade")),
        Ordering::Equal => {
            if allow_downgrade {
                Ok((pkg_ver, "same"))
            } else {
                Err(format!(
                    "上传的更新包版本 v{pkg_ver} 与当前运行版本 v{current_ver} 相同，无需重复安装（如需覆盖安装请勾选允许同版本/降级安装）"
                ))
            }
        }
        Ordering::Less => {
            if allow_downgrade {
                Ok((pkg_ver, "downgrade"))
            } else {
                Err(format!(
                    "上传的更新包版本 v{pkg_ver} 低于当前运行版本 v{current_ver}，已拦截降级安装（如需强制降级请勾选允许同版本/降级安装）"
                ))
            }
        }
    }
}

pub fn detect_qts_environment() -> QtsEnvInfo {
    let qpkg_conf = Path::new("/etc/config/qpkg.conf");
    let getcfg = Path::new("/sbin/getcfg");
    if !qpkg_conf.is_file() || !getcfg.is_file() {
        return QtsEnvInfo {
            is_qts: false,
            install_path: None,
            installed_version: None,
        };
    }

    let query_cfg = |field: &str| -> Option<String> {
        let out = Command::new(getcfg)
            .args(["-f", "/etc/config/qpkg.conf", "QnapMediaHub", field])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    };

    QtsEnvInfo {
        is_qts: true,
        install_path: query_cfg("Install_Path"),
        installed_version: query_cfg("Version"),
    }
}

fn updates_dir(paths: &AppPaths) -> PathBuf {
    paths.tmp_dir.join("updates")
}

fn state_file_path(paths: &AppPaths) -> PathBuf {
    updates_dir(paths).join("update-state.json")
}

fn updater_log_path(paths: &AppPaths) -> PathBuf {
    paths.logs_dir.join("updater.log")
}

fn read_persisted_state(paths: &AppPaths) -> Option<PersistedUpdateState> {
    let text = fs::read_to_string(state_file_path(paths)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_persisted_state(paths: &AppPaths, state: &PersistedUpdateState) {
    let dir = updates_dir(paths);
    let _ = fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = fs::write(state_file_path(paths), json);
    }
}

const MAX_UPDATER_LOG_BYTES: u64 = 2 * 1024 * 1024;

fn append_updater_log(paths: &AppPaths, line: &str) {
    let _ = fs::create_dir_all(&paths.logs_dir);
    let log_path = updater_log_path(paths);
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= MAX_UPDATER_LOG_BYTES {
            let rotated = log_path.with_extension("log.1");
            let _ = fs::rename(&log_path, rotated);
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        let _ = writeln!(f, "[{}] {}", now_iso(), line);
    }
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn spawn_qts_installer(
    paths: &AppPaths,
    qpkg_path: &Path,
    target_version: &str,
) -> Result<PathBuf, String> {
    let upd_dir = updates_dir(paths);
    fs::create_dir_all(&upd_dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
    fs::create_dir_all(&paths.logs_dir).map_err(|e| format!("创建日志目录失败: {e}"))?;

    let script_path = upd_dir.join("apply-update.sh");
    let state_path = state_file_path(paths);
    let log_path = updater_log_path(paths);
    let started_at = now_iso();

    write_persisted_state(
        paths,
        &PersistedUpdateState {
            status: "installing".to_string(),
            target_version: target_version.to_string(),
            started_at: started_at.clone(),
            finished_at: None,
            message: format!("正在安装 QnapMediaHub {target_version}..."),
            exit_code: None,
        },
    );

    let script = format!(
        r#"#!/bin/sh
QPKG_FILE={qpkg_file}
STATE_FILE={state_file}
LOG_FILE={log_file}
TARGET_VER={target_ver}
STARTED_AT={started_at}
export TMPDIR={tmp_dir}

log_msg() {{
  printf '[%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >> "$LOG_FILE"
}}

json_escape() {{
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g' | tr '\r\n' '  '
}}

write_state() {{
  STATUS="$1"
  MSG="$(json_escape "$2")"
  CODE="$3"
  VER_ESC="$(json_escape "$TARGET_VER")"
  FINISHED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  printf '{{"status":"%s","target_version":"%s","started_at":"%s","finished_at":"%s","message":"%s","exit_code":%s}}\n' \
    "$STATUS" "$VER_ESC" "$STARTED_AT" "$FINISHED_AT" "$MSG" "$CODE" > "$STATE_FILE"
}}

# 安装前备份现有二进制，失败时自动回滚
INSTALL_DIR=""
if [ -x /sbin/getcfg ] && [ -f /etc/config/qpkg.conf ]; then
  INSTALL_DIR="$(/sbin/getcfg -f /etc/config/qpkg.conf QnapMediaHub Install_Path 2>/dev/null || true)"
fi
BIN_BAK=""
if [ -n "$INSTALL_DIR" ] && [ -f "$INSTALL_DIR/qnap-media-hub" ]; then
  BIN_BAK="$TMPDIR/qnap-media-hub.bak"
  cp -f "$INSTALL_DIR/qnap-media-hub" "$BIN_BAK" 2>/dev/null || BIN_BAK=""
fi

log_msg "Preparing detached QPKG upgrade to $TARGET_VER ($QPKG_FILE)"
sleep 2

sh "$QPKG_FILE" >> "$LOG_FILE" 2>&1
RC=$?
log_msg "QPKG installer exited with code $RC"

if [ "$RC" -eq 0 ] || [ "$RC" -eq 10 ]; then
  [ -n "$BIN_BAK" ] && rm -f "$BIN_BAK" 2>/dev/null || true
  write_state "succeeded" "已成功升级至 $TARGET_VER" "$RC"
  rm -f "$QPKG_FILE"
  if [ -x /etc/init.d/QnapMediaHub.sh ]; then
    /etc/init.d/QnapMediaHub.sh status >/dev/null 2>&1 || /etc/init.d/QnapMediaHub.sh start >> "$LOG_FILE" 2>&1 || true
  fi
  exit 0
else
  if [ -n "$BIN_BAK" ] && [ -f "$BIN_BAK" ] && [ -n "$INSTALL_DIR" ]; then
    cp -f "$BIN_BAK" "$INSTALL_DIR/qnap-media-hub" 2>/dev/null || true
    chmod 755 "$INSTALL_DIR/qnap-media-hub" 2>/dev/null || true
    rm -f "$BIN_BAK" 2>/dev/null || true
    log_msg "Restored previous binary backup after failed upgrade"
  fi
  write_state "failed" "安装失败（退出码 $RC），已尝试回滚并恢复原服务" "$RC"
  if [ -x /etc/init.d/QnapMediaHub.sh ]; then
    /etc/init.d/QnapMediaHub.sh start >> "$LOG_FILE" 2>&1 || true
  fi
  exit "$RC"
fi
"#,
        qpkg_file = shell_single_quote(&qpkg_path.to_string_lossy()),
        state_file = shell_single_quote(&state_path.to_string_lossy()),
        log_file = shell_single_quote(&log_path.to_string_lossy()),
        target_ver = shell_single_quote(target_version),
        started_at = shell_single_quote(&started_at),
        tmp_dir = shell_single_quote(&paths.tmp_dir.to_string_lossy()),
    );

    fs::write(&script_path, script).map_err(|e| format!("写入升级脚本失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755));
    }

    let setsid_bin = ["/usr/bin/setsid", "/bin/setsid", "setsid"]
        .into_iter()
        .find(|cand| {
            if cand.starts_with('/') {
                Path::new(cand).is_file()
            } else {
                Command::new("which")
                    .arg(cand)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            }
        });

    let mut cmd = if let Some(bin) = setsid_bin {
        let mut c = Command::new(bin);
        c.arg("sh").arg(&script_path);
        c
    } else {
        let mut c = Command::new("nohup");
        c.arg("sh").arg(&script_path);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动后台升级进程失败: {e}"))?;

    append_updater_log(
        paths,
        &format!("Spawned detached installer script for {target_version}"),
    );
    Ok(script_path)
}

fn build_http_client(http_proxy: &str, timeout_secs: u64) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(UPDATER_UA);
    let proxy = http_proxy.trim();
    if !proxy.is_empty() {
        let p = reqwest::Proxy::all(proxy).map_err(|e| format!("HTTP 代理配置无效: {e}"))?;
        builder = builder.proxy(p);
    }
    builder
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))
}

fn release_to_info(rel: GhRelease) -> Option<UpdateReleaseInfo> {
    let qpkg_asset = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with(".qpkg") && a.name.contains("arm_64"))
        .or_else(|| rel.assets.iter().find(|a| a.name.ends_with(".qpkg")))?;

    let checksum_url = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    let version = parse_qpkg_version_from_filename(&qpkg_asset.name)
        .unwrap_or_else(|| rel.tag_name.trim_start_matches(['v', 'V']).to_string());

    Some(UpdateReleaseInfo {
        version,
        tag_name: rel.tag_name.clone(),
        name: rel.name.filter(|s| !s.trim().is_empty()).unwrap_or(rel.tag_name),
        prerelease: rel.prerelease,
        published_at: rel.published_at,
        html_url: rel.html_url,
        body: rel.body.unwrap_or_default(),
        asset_name: qpkg_asset.name.clone(),
        asset_size: qpkg_asset.size,
        asset_download_url: qpkg_asset.browser_download_url.clone(),
        checksum_url,
    })
}

impl UpdaterManager {
    pub fn new() -> Self {
        Self {
            runtime: Arc::new(Mutex::new(UpdateRuntimeState::default())),
            busy: Arc::new(AtomicBool::new(false)),
            api_base_override: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_api_base_override(&self, base: Option<String>) {
        if let Ok(mut guard) = self.api_base_override.lock() {
            *guard = base;
        }
    }

    fn effective_api_base(&self) -> String {
        self.api_base_override
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| GITHUB_API_DEFAULT.to_string())
            .trim_end_matches('/')
            .to_string()
    }

    fn update_runtime(&self, f: impl FnOnce(&mut UpdateRuntimeState)) {
        if let Ok(mut guard) = self.runtime.lock() {
            f(&mut guard);
        }
    }

    pub fn get_status(&self, db: &Database, paths: &AppPaths) -> UpdateStatusSnapshot {
        let settings = db.get_settings().unwrap_or_default();
        let cur = current_version();
        let rt = self
            .runtime
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let update_available = rt
            .latest_release
            .as_ref()
            .map(|r| compare_versions(&r.version, &cur) == Ordering::Greater)
            .unwrap_or(false);

        UpdateStatusSnapshot {
            current_version: cur,
            build_version: BUILD_VERSION.to_string(),
            git_sha: BUILD_GIT_SHA.to_string(),
            channel: normalize_channel(&settings.update_channel).to_string(),
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            qts: detect_qts_environment(),
            update_available,
            phase: rt.phase,
            message: rt.message,
            progress_percent: rt.progress_percent,
            downloaded_bytes: rt.downloaded_bytes,
            total_bytes: rt.total_bytes,
            last_checked_at: rt.last_checked_at,
            latest_release: rt.latest_release,
            downloaded_file: rt.downloaded_file,
            downloaded_sha256: rt.downloaded_sha256,
            last_error: rt.last_error,
            last_install_state: read_persisted_state(paths),
        }
    }

    pub async fn check_for_updates(
        &self,
        db: &Database,
        paths: &AppPaths,
        events: Option<&EventBus>,
    ) -> Result<UpdateStatusSnapshot, String> {
        let settings = db.get_settings().unwrap_or_default();
        let repo = DEFAULT_GITHUB_REPO;
        let channel = normalize_channel(&settings.update_channel);
        let api_base = self.effective_api_base();
        let client = build_http_client(&settings.http_proxy, 15)?;

        let prev_phase = self
            .runtime
            .lock()
            .map(|g| g.phase.clone())
            .unwrap_or_else(|_| "idle".to_string());
        if !self.busy.load(AtomicOrdering::SeqCst) {
            self.update_runtime(|rt| {
                rt.phase = "checking".to_string();
                rt.message = "正在检查更新...".to_string();
                rt.last_error = None;
            });
        }

        let rel_res = self.fetch_latest_release(&client, &api_base, repo, channel).await;
        match rel_res {
            Ok(Some(info)) => {
                let cur = current_version();
                let is_newer = compare_versions(&info.version, &cur) == Ordering::Greater;
                let msg = if is_newer {
                    format!("发现新版本 {}（当前 {}）", info.version, cur)
                } else {
                    format!("当前已是最新版本（{}）", cur)
                };
                self.update_runtime(|rt| {
                    if !self.busy.load(AtomicOrdering::SeqCst) {
                        rt.phase = if rt.downloaded_file.is_some()
                            && rt
                                .latest_release
                                .as_ref()
                                .map(|x| x.version == info.version)
                                .unwrap_or(false)
                        {
                            prev_phase
                        } else {
                            "idle".to_string()
                        };
                    }
                    rt.message = msg.clone();
                    rt.last_checked_at = Some(now_iso());
                    rt.latest_release = Some(info.clone());
                    rt.last_error = None;
                });
                if is_newer {
                    append_updater_log(
                        paths,
                        &format!(
                            "Checked updates ({repo}, channel={channel}): new version {} available (current {cur})",
                            info.version
                        ),
                    );
                    if let Some(bus) = events {
                        bus.emit_alert(
                            db,
                            "info",
                            "updater",
                            &format!("发现新版本插件 {}", info.version),
                            Some(&format!("当前版本：{cur}，渠道：{channel}")),
                        );
                    }
                } else {
                    // 自动检查且已是最新时仅记 debug 日志，避免每日唤醒 QNAP 机械硬盘写 updater.log
                    tracing::debug!(
                        repo = %repo,
                        channel = %channel,
                        current = %cur,
                        latest = %info.version,
                        "检查更新：已是最新版本"
                    );
                }
                Ok(self.get_status(db, paths))
            }
            Ok(None) => {
                append_updater_log(
                    paths,
                    &format!(
                        "Checked updates ({repo}, channel={channel}): no matching ARM64 QPKG release found"
                    ),
                );
                let msg = if channel == "prerelease" {
                    "尚未找到包含 ARM64 .qpkg 的 Release 版本".to_string()
                } else {
                    "尚未找到包含 ARM64 .qpkg 的正式版本 Release".to_string()
                };
                self.update_runtime(|rt| {
                    if !self.busy.load(AtomicOrdering::SeqCst) {
                        rt.phase = "idle".to_string();
                    }
                    rt.message = msg.clone();
                    rt.last_checked_at = Some(now_iso());
                    rt.latest_release = None;
                    rt.last_error = None;
                });
                Ok(self.get_status(db, paths))
            }
            Err(e) => {
                append_updater_log(
                    paths,
                    &format!("Check updates failed ({repo}, channel={channel}): {e}"),
                );
                self.update_runtime(|rt| {
                    if !self.busy.load(AtomicOrdering::SeqCst) {
                        rt.phase = "failed".to_string();
                    }
                    rt.message = format!("检查更新失败：{e}");
                    rt.last_checked_at = Some(now_iso());
                    rt.last_error = Some(e.clone());
                });
                Err(e)
            }
        }
    }

    async fn fetch_latest_release(
        &self,
        client: &reqwest::Client,
        api_base: &str,
        repo: &str,
        channel: &str,
    ) -> Result<Option<UpdateReleaseInfo>, String> {
        let send_get = |url: String| {
            client
                .get(url)
                .header(ACCEPT, "application/vnd.github+json")
                .send()
        };

        if channel == "stable" {
            let url = format!("{api_base}/repos/{repo}/releases/latest");
            let resp = send_get(url)
                .await
                .map_err(|e| format!("请求 GitHub API 失败: {e}"))?;
            if resp.status().is_success() {
                let rel: GhRelease = resp
                    .json()
                    .await
                    .map_err(|e| format!("解析 GitHub Release 失败: {e}"))?;
                if !rel.draft && !rel.prerelease {
                    if let Some(info) = release_to_info(rel) {
                        return Ok(Some(info));
                    }
                }
            } else if resp.status() != reqwest::StatusCode::NOT_FOUND {
                return Err(format!("GitHub API 返回 HTTP {}", resp.status()));
            }
        }

        // 回退读取最近 Release 列表（stable 过滤掉 prerelease，prerelease 全部包含）
        let list_url = format!("{api_base}/repos/{repo}/releases?per_page=10");
        let resp = send_get(list_url)
            .await
            .map_err(|e| format!("请求 GitHub Releases 列表失败: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("GitHub API 返回 HTTP {}", resp.status()));
        }
        let releases: Vec<GhRelease> = resp
            .json()
            .await
            .map_err(|e| format!("解析 GitHub Releases 列表失败: {e}"))?;
        for rel in releases {
            if rel.draft {
                continue;
            }
            if channel == "stable" && rel.prerelease {
                continue;
            }
            if let Some(info) = release_to_info(rel) {
                return Ok(Some(info));
            }
        }
        Ok(None)
    }

    pub async fn start_update(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        events: EventBus,
        download_only: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        if self
            .busy
            .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
            .is_err()
        {
            return Err("已有更新任务正在进行中，请稍候".to_string());
        }

        let has_release = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.latest_release.clone())
            .is_some();
        if !has_release {
            self.busy.store(false, AtomicOrdering::SeqCst);
            let snap = self.check_for_updates(&db, &paths, None).await?;
            if snap.latest_release.is_none() {
                return Err("当前未发现可下载的更新包".to_string());
            }
            if self
                .busy
                .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
                .is_err()
            {
                return Err("已有更新任务正在进行中，请稍候".to_string());
            }
        }

        let cur = current_version();
        let rel_ver = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.latest_release.as_ref().map(|r| r.version.clone()))
            .ok_or_else(|| {
                self.busy.store(false, AtomicOrdering::SeqCst);
                "当前未发现可下载的更新包".to_string()
            })?;
        if compare_versions(&rel_ver, &cur) != Ordering::Greater {
            self.busy.store(false, AtomicOrdering::SeqCst);
            return Err(format!("当前已是最新版本（v{cur}），无需升级"));
        }

        self.update_runtime(|rt| {
            rt.phase = "downloading".to_string();
            rt.message = "正在准备下载更新包...".to_string();
            rt.progress_percent = 0;
            rt.downloaded_bytes = 0;
            rt.total_bytes = rt
                .latest_release
                .as_ref()
                .map(|r| r.asset_size)
                .unwrap_or(0);
            rt.last_error = None;
        });

        let mgr = self.clone();
        let db_bg = db.clone();
        let paths_bg = paths.clone();
        tokio::spawn(async move {
            let _ = mgr
                .run_update_inner(db_bg, paths_bg, events, download_only)
                .await;
        });

        Ok(self.get_status(&db, &paths))
    }

    pub async fn execute_update_now(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        events: EventBus,
        download_only: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        if self
            .busy
            .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
            .is_err()
        {
            return Err("已有更新任务正在进行中，请稍候".to_string());
        }
        let has_release = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.latest_release.clone())
            .is_some();
        if !has_release {
            self.busy.store(false, AtomicOrdering::SeqCst);
            let snap = self.check_for_updates(&db, &paths, None).await?;
            if snap.latest_release.is_none() {
                return Err("当前未发现可下载的更新包".to_string());
            }
            if self
                .busy
                .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
                .is_err()
            {
                return Err("已有更新任务正在进行中，请稍候".to_string());
            }
        }
        let cur = current_version();
        let rel_ver = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.latest_release.as_ref().map(|r| r.version.clone()))
            .ok_or_else(|| {
                self.busy.store(false, AtomicOrdering::SeqCst);
                "当前未发现可下载的更新包".to_string()
            })?;
        if compare_versions(&rel_ver, &cur) != Ordering::Greater {
            self.busy.store(false, AtomicOrdering::SeqCst);
            return Err(format!("当前已是最新版本（v{cur}），无需升级"));
        }
        self.run_update_inner(db, paths, events, download_only).await
    }

    async fn run_update_inner(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        events: EventBus,
        download_only: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        let result = self
            .run_update_steps(&db, &paths, &events, download_only)
            .await;
        self.busy.store(false, AtomicOrdering::SeqCst);
        match result {
            Ok(snap) => Ok(snap),
            Err(e) => {
                append_updater_log(&paths, &format!("Update failed: {e}"));
                self.update_runtime(|rt| {
                    rt.phase = "failed".to_string();
                    rt.message = format!("更新失败：{e}");
                    rt.last_error = Some(e.clone());
                });
                events.emit_alert(&db, "error", "updater", "插件更新失败", Some(&e));
                Err(e)
            }
        }
    }

    async fn run_update_steps(
        &self,
        db: &Database,
        paths: &AppPaths,
        events: &EventBus,
        download_only: bool,
    ) -> Result<UpdateStatusSnapshot, String> {
        let settings = db.get_settings().unwrap_or_default();
        let release = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.latest_release.clone())
            .ok_or_else(|| "未找到目标 Release 信息，请先检查更新".to_string())?;

        if !is_safe_update_filename(&release.asset_name) {
            return Err(format!("更新包文件名不安全：{}", release.asset_name));
        }

        let upd_dir = updates_dir(paths);
        fs::create_dir_all(&upd_dir).map_err(|e| format!("创建临时更新目录失败: {e}"))?;
        let part_path = upd_dir.join(format!("{}.part", release.asset_name));
        let final_path = upd_dir.join(&release.asset_name);
        let _ = fs::remove_file(&part_path);

        let client = build_http_client(&settings.http_proxy, 300)?;
        let mirror_prefix = settings.update_github_proxy.trim();
        let dl_url = apply_github_proxy(&release.asset_download_url, mirror_prefix);

        append_updater_log(
            paths,
            &format!(
                "Downloading {} (version {}) from {}",
                release.asset_name, release.version, dl_url
            ),
        );
        self.update_runtime(|rt| {
            rt.phase = "downloading".to_string();
            rt.message = format!("正在下载 {}...", release.asset_name);
            rt.downloaded_bytes = 0;
            rt.total_bytes = release.asset_size;
            rt.progress_percent = 0;
        });

        let mut resp = client
            .get(&dl_url)
            .send()
            .await
            .map_err(|e| format!("下载更新包请求失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("下载更新包失败：HTTP {}", resp.status()));
        }

        let total = resp
            .content_length()
            .filter(|&n| n > 0)
            .unwrap_or(release.asset_size);
        let mut out_file = File::create(&part_path)
            .map_err(|e| format!("创建临时更新文件失败: {e}"))?;
        let mut downloaded: u64 = 0;

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| {
                let _ = fs::remove_file(&part_path);
                format!("下载更新包流中断: {e}")
            })?
        {
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_UPLOAD_QPKG_BYTES {
                drop(out_file);
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "更新包下载体积超过 {}MB 安全上限，已中止",
                    MAX_UPLOAD_QPKG_BYTES / (1024 * 1024)
                ));
            }
            out_file.write_all(&chunk).map_err(|e| {
                let _ = fs::remove_file(&part_path);
                format!("写入临时更新文件失败: {e}")
            })?;
            let pct = downloaded
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |v| v.min(100) as u8);
            self.update_runtime(|rt| {
                rt.downloaded_bytes = downloaded;
                rt.total_bytes = total;
                rt.progress_percent = pct;
            });
        }
        out_file
            .flush()
            .map_err(|e| format!("刷新临时更新文件失败: {e}"))?;
        drop(out_file);

        // 下载并解析可选 SHA256SUMS.txt
        self.update_runtime(|rt| {
            rt.phase = "verifying".to_string();
            rt.message = "正在校验更新包完整性与 QPKG 尾标...".to_string();
            rt.progress_percent = 100;
        });

        let expected_sha = match &release.checksum_url {
            Some(cs_url) => {
                // 优先直连官方地址获取 SHA256SUMS.txt 降低镜像单点风险；直连失败且配置了加速镜像时回退至镜像前缀
                let cs_resp = if !mirror_prefix.is_empty() {
                    let direct_client = build_http_client(&settings.http_proxy, 10)?;
                    match direct_client.get(cs_url).send().await {
                        Ok(r) if r.status().is_success() => r,
                        _ => {
                            let proxied_cs = apply_github_proxy(cs_url, mirror_prefix);
                            client.get(&proxied_cs).send().await.map_err(|e| {
                                let _ = fs::remove_file(&part_path);
                                format!("下载 SHA256SUMS.txt 失败: {e}")
                            })?
                        }
                    }
                } else {
                    client.get(cs_url).send().await.map_err(|e| {
                        let _ = fs::remove_file(&part_path);
                        format!("下载 SHA256SUMS.txt 失败: {e}")
                    })?
                };
                if !cs_resp.status().is_success() {
                    let _ = fs::remove_file(&part_path);
                    return Err(format!(
                        "下载 SHA256SUMS.txt 失败：HTTP {}",
                        cs_resp.status()
                    ));
                }
                let cs_text = cs_resp.text().await.map_err(|e| {
                    let _ = fs::remove_file(&part_path);
                    format!("读取 SHA256SUMS.txt 失败: {e}")
                })?;
                match parse_sha256sums(&cs_text, &release.asset_name) {
                    Some(h) => Some(h),
                    None => {
                        let _ = fs::remove_file(&part_path);
                        return Err(format!(
                            "SHA256SUMS.txt 中未找到 {} 的校验和",
                            release.asset_name
                        ));
                    }
                }
            }
            None => {
                let _ = fs::remove_file(&part_path);
                return Err("该 Release 缺少 SHA256SUMS.txt，出于安全考虑已拒绝自动安装".to_string());
            }
        };

        let expected_size = if release.asset_size > 0 {
            Some(release.asset_size)
        } else {
            None
        };

        let verified = match verify_qpkg_file(&part_path, expected_size, expected_sha.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&part_path);
                return Err(e);
            }
        };
        if let Some(ref pkg_name) = verified.qpkg_name {
            if !pkg_name.eq_ignore_ascii_case("QnapMediaHub") {
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "下载的更新包标识 ({pkg_name}) 不属于 QnapMediaHub，已拒绝安装"
                ));
            }
        }

        fs::rename(&part_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&part_path);
            format!("落盘更新包失败: {e}")
        })?;
        append_updater_log(
            paths,
            &format!(
                "Verified {} ({} bytes, sha256={}, qpkg_checksum={})",
                release.asset_name, verified.size, verified.sha256, verified.qpkg_checksum
            ),
        );

        let qts = detect_qts_environment();
        if download_only || !qts.is_qts {
            let msg = if qts.is_qts {
                format!(
                    "已下载并校验更新包 {}（SHA-256 已通过）",
                    release.asset_name
                )
            } else {
                format!(
                    "当前非 QNAP QTS 环境，已完成 {} 下载与 4 重校验，可直接下载后手动上传至 NAS App Center 安装",
                    release.asset_name
                )
            };
            self.update_runtime(|rt| {
                rt.phase = "ready".to_string();
                rt.message = msg;
                rt.downloaded_file = Some(release.asset_name.clone());
                rt.downloaded_sha256 = Some(verified.sha256.clone());
                rt.last_error = None;
            });
            return Ok(self.get_status(db, paths));
        }

        // QTS 环境：先热备 SQLite，再脱离进程组执行安装
        self.update_runtime(|rt| {
            rt.phase = "backing_up".to_string();
            rt.message = "升级前正在热备份 SQLite 数据库...".to_string();
            rt.downloaded_file = Some(release.asset_name.clone());
            rt.downloaded_sha256 = Some(verified.sha256.clone());
        });

        let keep = settings.butler_backup_keep;
        match scheduler::create_database_backup(db, paths, keep) {
            Ok((fname, sz, pruned)) => {
                append_updater_log(
                    paths,
                    &format!("Pre-upgrade DB backup created: {fname} ({sz} bytes, pruned {pruned})"),
                );
            }
            Err(e) => {
                return Err(format!("升级前数据库热备份失败，已中止安装：{e}"));
            }
        }

        self.update_runtime(|rt| {
            rt.phase = "installing".to_string();
            rt.message = format!(
                "正在启动 QTS 安装程序升级至 {}，服务将在数秒后重启...",
                release.version
            );
        });
        events.emit_alert(
            db,
            "info",
            "updater",
            &format!("开始升级插件至 {}", release.version),
            Some("已完成校验与数据库热备份，正在调用 QPKG 安装程序"),
        );

        spawn_qts_installer(paths, &final_path, &release.version)?;
        Ok(self.get_status(db, paths))
    }

    pub fn try_begin_manual_upload(
        &self,
        paths: &AppPaths,
        filename: &str,
    ) -> Result<PathBuf, String> {
        if !is_safe_update_filename(filename) {
            return Err(format!(
                "更新包文件名非法：{filename}（仅支持安全命名的 .qpkg 文件）"
            ));
        }
        if self
            .busy
            .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
            .is_err()
        {
            return Err("已有更新任务正在进行中，请稍候".to_string());
        }
        let upd_dir = updates_dir(paths);
        if let Err(e) = fs::create_dir_all(&upd_dir) {
            self.busy.store(false, AtomicOrdering::SeqCst);
            return Err(format!("创建临时更新目录失败: {e}"));
        }
        let part_path = upd_dir.join(format!("{filename}.part"));
        let _ = fs::remove_file(&part_path);
        self.update_runtime(|rt| {
            rt.phase = "verifying".to_string();
            rt.message = format!("正在接收并校验手动更新包 {filename}...");
            rt.progress_percent = 100;
            rt.last_error = None;
        });
        Ok(part_path)
    }

    pub fn abort_manual_upload(&self, paths: &AppPaths, part_path: &Path, err: &str) {
        let _ = fs::remove_file(part_path);
        self.busy.store(false, AtomicOrdering::SeqCst);
        append_updater_log(paths, &format!("Manual upload failed: {err}"));
        self.update_runtime(|rt| {
            rt.phase = "failed".to_string();
            rt.message = format!("手动更新失败：{err}");
            rt.last_error = Some(err.to_string());
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finalize_manual_upload(
        &self,
        db: &Database,
        paths: &AppPaths,
        events: &EventBus,
        filename: &str,
        part_path: &Path,
        allow_downgrade: bool,
        download_only: bool,
    ) -> Result<(UpdateStatusSnapshot, String, &'static str), String> {
        struct BusyReset<'a>(&'a AtomicBool);
        impl Drop for BusyReset<'_> {
            fn drop(&mut self) {
                self.0.store(false, AtomicOrdering::SeqCst);
            }
        }
        let _guard = BusyReset(&self.busy);

        let verified = match verify_qpkg_file(part_path, None, None) {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(part_path);
                append_updater_log(
                    paths,
                    &format!("Manual upload rejected ({filename}): {e}"),
                );
                self.update_runtime(|rt| {
                    rt.phase = "failed".to_string();
                    rt.message = format!("手动更新包校验失败：{e}");
                    rt.last_error = Some(e.clone());
                });
                return Err(e);
            }
        };

        let cur = current_version();
        let (pkg_ver, relation) =
            match validate_uploaded_qpkg_metadata(filename, &verified, &cur, allow_downgrade) {
                Ok(v) => v,
                Err(e) => {
                    let _ = fs::remove_file(part_path);
                    append_updater_log(
                        paths,
                        &format!("Manual upload version check failed ({filename}, current={cur}): {e}"),
                    );
                    self.update_runtime(|rt| {
                        rt.phase = "failed".to_string();
                        rt.message = format!("手动更新版本检查未通过：{e}");
                        rt.last_error = Some(e.clone());
                    });
                    return Err(e);
                }
            };

        let final_path = updates_dir(paths).join(filename);
        if let Err(e) = fs::rename(part_path, &final_path) {
            let _ = fs::remove_file(part_path);
            let msg = format!("落盘手动更新包失败: {e}");
            append_updater_log(paths, &format!("Manual upload failed ({filename}): {msg}"));
            self.update_runtime(|rt| {
                rt.phase = "failed".to_string();
                rt.message = msg.clone();
                rt.last_error = Some(msg.clone());
            });
            return Err(msg);
        }

        append_updater_log(
            paths,
            &format!(
                "Manual upload verified: {filename} (version={pkg_ver}, relation={relation}, size={}, sha256={}, qpkg_checksum={})",
                verified.size, verified.sha256, verified.qpkg_checksum
            ),
        );

        let qts = detect_qts_environment();
        if download_only || !qts.is_qts {
            let suffix = if !qts.is_qts {
                "（当前非 QTS 环境，不执行安装）"
            } else {
                ""
            };
            self.update_runtime(|rt| {
                rt.phase = "ready".to_string();
                rt.message = format!(
                    "已完成手动更新包 {filename}（v{pkg_ver}）完整性与版本检查{suffix}"
                );
                rt.downloaded_file = Some(filename.to_string());
                rt.downloaded_sha256 = Some(verified.sha256.clone());
                rt.last_error = None;
            });
            return Ok((self.get_status(db, paths), pkg_ver, relation));
        }

        let settings = db.get_settings().unwrap_or_default();
        self.update_runtime(|rt| {
            rt.phase = "backing_up".to_string();
            rt.message = "升级前正在热备份 SQLite 数据库...".to_string();
            rt.downloaded_file = Some(filename.to_string());
            rt.downloaded_sha256 = Some(verified.sha256.clone());
        });

        let keep = settings.butler_backup_keep;
        match scheduler::create_database_backup(db, paths, keep) {
            Ok((fname, sz, pruned)) => {
                append_updater_log(
                    paths,
                    &format!("Pre-upgrade DB backup created: {fname} ({sz} bytes, pruned {pruned})"),
                );
            }
            Err(e) => {
                let msg = format!("升级前数据库热备份失败，已中止安装：{e}");
                append_updater_log(paths, &format!("Manual upload failed: {msg}"));
                self.update_runtime(|rt| {
                    rt.phase = "failed".to_string();
                    rt.message = msg.clone();
                    rt.last_error = Some(msg.clone());
                });
                return Err(msg);
            }
        }

        self.update_runtime(|rt| {
            rt.phase = "installing".to_string();
            rt.message = format!(
                "正在启动 QTS 安装程序升级至 {pkg_ver}，服务将在数秒后重启..."
            );
        });
        events.emit_alert(
            db,
            "info",
            "updater",
            &format!("开始手动升级插件至 {pkg_ver}"),
            Some("已完成完整性、包标识、版本检查与数据库热备份，正在调用 QPKG 安装程序"),
        );

        if let Err(e) = spawn_qts_installer(paths, &final_path, &pkg_ver) {
            append_updater_log(paths, &format!("Manual upload spawn failed: {e}"));
            self.update_runtime(|rt| {
                rt.phase = "failed".to_string();
                rt.message = format!("启动安装程序失败：{e}");
                rt.last_error = Some(e.clone());
            });
            return Err(e);
        }
        Ok((self.get_status(db, paths), pkg_ver, relation))
    }

    pub fn get_downloaded_package_path(&self, paths: &AppPaths) -> Option<(PathBuf, String)> {
        let fname = self
            .runtime
            .lock()
            .ok()
            .and_then(|g| g.downloaded_file.clone())?;
        if !is_safe_update_filename(&fname) {
            return None;
        }
        let full = updates_dir(paths).join(&fname);
        if full.is_file() {
            Some((full, fname))
        } else {
            None
        }
    }

    pub fn read_updater_log(&self, paths: &AppPaths, max_lines: usize) -> String {
        use std::io::{Read, Seek, SeekFrom};
        const MAX_TAIL: u64 = 256 * 1024;
        let Ok(mut file) = fs::File::open(updater_log_path(paths)) else {
            return String::new();
        };
        let Ok(meta) = file.metadata() else {
            return String::new();
        };
        let start = meta.len().saturating_sub(MAX_TAIL);
        let _ = file.seek(SeekFrom::Start(start));
        let mut buf = Vec::new();
        let _ = file.take(MAX_TAIL).read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(max_lines.max(1));
        lines[from..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn build_mock_qpkg_bytes_with_meta(
        payload_len: usize,
        qpkg_name: &str,
        qpkg_ver: &str,
    ) -> (Vec<u8>, String) {
        let mut data = b"#!/bin/sh\necho mock QPKG installer\nexit 10\n".to_vec();
        let min_body = payload_len.max(200);
        data.resize(min_body, b'X');
        let total_size = (data.len() + 100) as u64;
        let checksum = compute_qpkg_encrypt_checksum(total_size);
        let mut tail = vec![b' '; 100];
        tail[40..50].copy_from_slice(checksum.as_bytes());
        let name_bytes = qpkg_name.as_bytes();
        let name_len = name_bytes.len().min(20);
        tail[60..60 + name_len].copy_from_slice(&name_bytes[..name_len]);
        let ver_bytes = qpkg_ver.as_bytes();
        let ver_len = ver_bytes.len().min(10);
        tail[80..80 + ver_len].copy_from_slice(&ver_bytes[..ver_len]);
        tail[90..100].copy_from_slice(b"QNAPQPKG  ");
        data.extend_from_slice(&tail);
        let sha = hex::encode(Sha256::digest(&data));
        (data, sha)
    }

    fn build_mock_qpkg_bytes(payload_len: usize) -> (Vec<u8>, String) {
        build_mock_qpkg_bytes_with_meta(payload_len, "QnapMediaHub", "1.0.0")
    }

    #[test]
    fn version_comparison_handles_3_and_4_segments() {
        assert_eq!(compare_versions("1.0.0", "1.0.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.0.1", "1.0.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0.2", "1.0.0.10"), Ordering::Less);
        assert_eq!(compare_versions("v1.1.0", "1.0.0.99"), Ordering::Greater);
        assert_eq!(compare_versions("V2.0.0", "1.9.9.9"), Ordering::Greater);
    }

    #[test]
    fn parses_qpkg_version_from_asset_filename() {
        assert_eq!(
            parse_qpkg_version_from_filename("QnapMediaHub_1.0.0.42_arm_64.qpkg").as_deref(),
            Some("1.0.0.42")
        );
        assert_eq!(
            parse_qpkg_version_from_filename("QnapMediaHub_1.2.3_arm_64.qpkg").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(parse_qpkg_version_from_filename("bad.txt"), None);
    }

    #[test]
    fn parses_sha256sums_correctly() {
        let sha = "a".repeat(64);
        let text = format!("{sha}  QnapMediaHub_1.0.0.1_arm_64.qpkg\n");
        assert_eq!(
            parse_sha256sums(&text, "QnapMediaHub_1.0.0.1_arm_64.qpkg").as_deref(),
            Some(sha.as_str())
        );
        assert_eq!(parse_sha256sums(&text, "other.qpkg"), None);
    }

    #[test]
    fn verify_qpkg_accepts_valid_and_rejects_tampered() {
        let tmp = TempDir::new().unwrap();
        let (bytes, sha) = build_mock_qpkg_bytes(1024);
        let p = tmp.path().join("ok.qpkg");
        fs::write(&p, &bytes).unwrap();

        let ok = verify_qpkg_file(&p, Some(bytes.len() as u64), Some(&sha)).unwrap();
        assert_eq!(ok.size, bytes.len() as u64);
        assert_eq!(ok.sha256, sha);

        // SHA-256 mismatch
        assert!(verify_qpkg_file(&p, Some(bytes.len() as u64), Some(&"0".repeat(64))).is_err());

        // Tampered tail flag
        let mut bad_flag = bytes.clone();
        let len = bad_flag.len();
        bad_flag[len - 1] = b'Z';
        let pf = tmp.path().join("bad_flag.qpkg");
        fs::write(&pf, &bad_flag).unwrap();
        assert!(verify_qpkg_file(&pf, None, None).is_err());

        // Tampered checksum
        let mut bad_cs = bytes.clone();
        bad_cs[len - 60] = b'9';
        let pc = tmp.path().join("bad_cs.qpkg");
        fs::write(&pc, &bad_cs).unwrap();
        assert!(verify_qpkg_file(&pc, None, None).is_err());
    }

    #[test]
    fn applies_github_proxy_safely() {
        let raw = "https://github.com/a/b/releases/download/v1/x.qpkg";
        assert_eq!(apply_github_proxy(raw, ""), raw);
        assert_eq!(
            apply_github_proxy(raw, "https://mirror.example.com/"),
            format!("https://mirror.example.com/{raw}")
        );
        assert_eq!(apply_github_proxy(raw, "invalid-prefix"), raw);
    }

    #[test]
    fn validates_uploaded_qpkg_identity_arch_and_version() {
        let tmp = TempDir::new().unwrap();
        let make = |name: &str, ver: &str, fname: &str| {
            let (bytes, _) = build_mock_qpkg_bytes_with_meta(512, name, ver);
            let p = tmp.path().join(fname);
            fs::write(&p, &bytes).unwrap();
            verify_qpkg_file(&p, None, None).unwrap()
        };

        let v_up = make("QnapMediaHub", "2.0.0", "QnapMediaHub_2.0.0_arm_64.qpkg");
        assert_eq!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_2.0.0_arm_64.qpkg", &v_up, "1.0.0", false)
                .unwrap(),
            ("2.0.0".to_string(), "upgrade")
        );

        let v_same = make("QnapMediaHub", "1.0.0", "QnapMediaHub_1.0.0_arm_64.qpkg");
        assert!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_1.0.0_arm_64.qpkg", &v_same, "1.0.0", false)
                .is_err()
        );
        assert_eq!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_1.0.0_arm_64.qpkg", &v_same, "1.0.0", true)
                .unwrap(),
            ("1.0.0".to_string(), "same")
        );

        let v_old = make("QnapMediaHub", "0.9.0", "QnapMediaHub_0.9.0_arm_64.qpkg");
        assert!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_0.9.0_arm_64.qpkg", &v_old, "1.0.0", false)
                .is_err()
        );
        assert_eq!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_0.9.0_arm_64.qpkg", &v_old, "1.0.0", true)
                .unwrap(),
            ("0.9.0".to_string(), "downgrade")
        );

        let v_other = make("PlexMediaServer", "9.0.0", "QnapMediaHub_9.0.0_arm_64.qpkg");
        assert!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_9.0.0_arm_64.qpkg", &v_other, "1.0.0", true)
                .unwrap_err()
                .contains("不属于 QnapMediaHub")
        );

        let v_mismatch = make("QnapMediaHub", "1.0.0", "QnapMediaHub_9.9.9_arm_64.qpkg");
        assert!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_9.9.9_arm_64.qpkg", &v_mismatch, "1.0.0", true)
                .unwrap_err()
                .contains("不一致")
        );

        let v_x86 = make("QnapMediaHub", "2.0.0", "QnapMediaHub_2.0.0_x86_64.qpkg");
        assert!(
            validate_uploaded_qpkg_metadata("QnapMediaHub_2.0.0_x86_64.qpkg", &v_x86, "1.0.0", false)
                .unwrap_err()
                .contains("架构不兼容")
        );
    }
}
