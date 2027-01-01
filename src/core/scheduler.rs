use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::Timelike;
use serde::Serialize;

use crate::config::AppPaths;
use crate::core::events::{EventBus, SessionTracker};
use crate::core::probe::ProbeManager;
use crate::core::scanner;
use crate::core::updater::UpdaterManager;
use crate::db::{now_iso, Database};

#[derive(Debug, Clone, Serialize)]
pub struct TaskStatus {
    pub name: String,
    pub label: String,
    pub description: String,
    pub last_run_at: Option<String>,
    pub last_result: Option<String>,
}

#[derive(Clone)]
pub struct SchedulerHandle {
    tasks: Arc<Mutex<Vec<TaskStatus>>>,
}

impl SchedulerHandle {
    pub fn new() -> Self {
        let tasks = vec![
            TaskStatus {
                name: "incremental_scan".to_string(),
                label: "定时增量扫描".to_string(),
                description: "按系统设置周期扫描全部媒体库新增与变更文件".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "refresh_metadata".to_string(),
                label: "定期刷新元数据".to_string(),
                description: "维护窗口内按 Butler 节流策略分批刷新过期条目（单轮上限 100 电影 + 100 剧集）".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "backup_database".to_string(),
                label: "数据库热备份".to_string(),
                description: "使用 SQLite VACUUM INTO 备份至 data/db/backups/".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "db_optimize".to_string(),
                label: "优化数据库".to_string(),
                description: "执行 SQLite PRAGMA optimize 优化查询索引".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "clean_bundles".to_string(),
                label: "清理孤立缓存包".to_string(),
                description: "移除未被引用的图片缓存及超过 24h 的 tmp 临时文件".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "cleanup_thumbs".to_string(),
                label: "清理过期缩略图".to_string(),
                description: "清理超过 30 天未访问的图片缩略图缓存".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "cleanup_sessions".to_string(),
                label: "回收过期会话".to_string(),
                description: "回收超过 5 分钟无心跳的过期播放会话".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "empty_trash".to_string(),
                label: "清空回收站".to_string(),
                description: "彻底清理标记为缺失的文件记录与空合集".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "check_update".to_string(),
                label: "检查插件更新".to_string(),
                description: "从 GitHub Releases 检查 QnapMediaHub 新版本并在维护窗口按策略自动更新".to_string(),
                last_run_at: None,
                last_result: None,
            },
        ];
        Self {
            tasks: Arc::new(Mutex::new(tasks)),
        }
    }

    pub fn list_tasks(&self) -> Vec<TaskStatus> {
        self.tasks.lock().map(|t| t.clone()).unwrap_or_default()
    }

    fn record_result(&self, name: &str, result: String) {
        if let Ok(mut list) = self.tasks.lock() {
            if let Some(t) = list.iter_mut().find(|x| x.name == name) {
                t.last_run_at = Some(now_iso());
                t.last_result = Some(result);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_task(
        &self,
        name: &str,
        db: &Database,
        paths: &AppPaths,
        probe: &ProbeManager,
        events: &EventBus,
        sessions: &SessionTracker,
        updater: &UpdaterManager,
    ) -> Result<String, String> {
        let msg = match name {
            "incremental_scan" => {
                let job =
                    scanner::scan_all_libraries_with_probe(db, paths, Some(probe), Some(events))
                        .await?;
                format!(
                    "完成：处理 {} / {} 个文件，失败 {}",
                    job.processed_files, job.total_files, job.failed_count
                )
            }
            "refresh_metadata" => {
                let total =
                    scanner::refresh_all_libraries_periodic(db, paths, Some(events)).await?;
                format!("已按 Butler 配额刷新 {total} 个过期媒体条目元数据")
            }
            "backup_database" => {
                let keep = db
                    .get_settings()
                    .map(|s| s.butler_backup_keep)
                    .unwrap_or(4);
                let db_c = db.clone();
                let paths_c = paths.clone();
                let (file, size, pruned) = tokio::task::spawn_blocking(move || {
                    create_database_backup(&db_c, &paths_c, keep)
                })
                .await
                .map_err(|e| format!("备份任务异常: {e}"))??;
                events.emit_alert(
                    db,
                    "info",
                    "maintenance",
                    "数据库备份完成",
                    Some(&format!("{file} ({size} B，清理旧备份 {pruned} 份)")),
                );
                format!("已生成备份 {file}（{size} B，清理旧备份 {pruned} 份）")
            }
            "db_optimize" => {
                let db_c = db.clone();
                tokio::task::spawn_blocking(move || {
                    db_c.run_optimize()?;
                    db_c.checkpoint();
                    Ok::<(), String>(())
                })
                .await
                .map_err(|e| format!("优化任务异常: {e}"))??;
                "SQLite PRAGMA optimize 与 WAL checkpoint 完成".to_string()
            }
            "clean_bundles" => {
                let db_c = db.clone();
                let paths_c = paths.clone();
                let (removed_imgs, removed_tmp, freed) = tokio::task::spawn_blocking(move || {
                    clean_bundles(&db_c, &paths_c)
                })
                .await
                .map_err(|e| format!("清理任务异常: {e}"))??;
                format!("已清理 {removed_imgs} 个孤立图片、{removed_tmp} 个临时文件（释放 {freed} B）")
            }
            "cleanup_thumbs" => {
                let thumbs_dir = paths.images_dir.join("thumbs");
                let max_mb = db
                    .get_settings()
                    .map(|s| s.thumb_cache_max_mb)
                    .unwrap_or(512);
                let (removed, lru_removed, lru_freed) = tokio::task::spawn_blocking(move || {
                    let rem = cleanup_old_files(&thumbs_dir, Duration::from_secs(30 * 86400));
                    let (lr, lf) = if max_mb > 0 {
                        enforce_dir_size_limit(&thumbs_dir, max_mb.saturating_mul(1024 * 1024))
                    } else {
                        (0, 0)
                    };
                    (rem, lr, lf)
                })
                .await
                .map_err(|e| format!("缩略图清理异常: {e}"))?;
                if lru_removed > 0 {
                    format!(
                        "已清理 {removed} 个过期缩略图，按容量上限（{max_mb} MB）LRU 淘汰 {lru_removed} 个（释放 {lru_freed} B）"
                    )
                } else {
                    format!("已清理 {removed} 个过期缩略图缓存")
                }
            }
            "cleanup_sessions" => {
                let removed = sessions.cleanup_stale(db, 300);
                format!("已回收 {removed} 个超时会话")
            }
            "empty_trash" => {
                let db_c = db.clone();
                let removed = tokio::task::spawn_blocking(move || db_c.empty_trash(None))
                    .await
                    .map_err(|e| format!("清空回收站异常: {e}"))??;
                format!("已清空回收站，移除 {removed} 条失效记录")
            }
            "check_update" => {
                let snap = updater.check_for_updates(db, paths, Some(events)).await?;
                snap.message
            }
            _ => return Err(format!("未知任务: {name}")),
        };
        self.record_result(name, msg.clone());
        Ok(msg)
    }

    pub fn start(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        probe: ProbeManager,
        events: EventBus,
        sessions: SessionTracker,
        updater: UpdaterManager,
    ) {
        let (_tx, rx) = tokio::sync::watch::channel(false);
        drop(self.start_with_shutdown(db, paths, probe, events, sessions, updater, rx));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_shutdown(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        probe: ProbeManager,
        events: EventBus,
        sessions: SessionTracker,
        updater: UpdaterManager,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let handle = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            let mut last_scan = Instant::now();
            let mut last_session_cleanup = Instant::now();
            let mut last_update_check: Option<Instant> = None;
            let started_at = Instant::now();
            let mut last_butler_date: Option<String> = None;

            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                if *shutdown.borrow() {
                    break;
                }
                let settings = db.get_settings().unwrap_or_default();

                if settings.butler_cleanup_sessions
                    && last_session_cleanup.elapsed() >= Duration::from_secs(300)
                {
                    last_session_cleanup = Instant::now();
                    let _ = handle
                        .run_task("cleanup_sessions", &db, &paths, &probe, &events, &sessions, &updater)
                        .await;
                }

                // 定时从 GitHub 检查插件更新（启动 5 分钟后首次检查）
                if settings.auto_update_enabled {
                    let check_interval =
                        Duration::from_secs(settings.update_check_interval_hours.clamp(1, 168) as u64 * 3600);
                    let due = match last_update_check {
                        None => started_at.elapsed() >= Duration::from_secs(300),
                        Some(t) => t.elapsed() >= check_interval,
                    };
                    if due {
                        last_update_check = Some(Instant::now());
                        let _ = handle
                            .run_task("check_update", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                }

                // 定时全库增量扫描（独立于夜间窗口）
                let interval_min = settings.scan_interval_minutes;
                if interval_min > 0
                    && last_scan.elapsed() >= Duration::from_secs(interval_min as u64 * 60)
                {
                    last_scan = Instant::now();
                    let _ = handle
                        .run_task("incremental_scan", &db, &paths, &probe, &events, &sessions, &updater)
                        .await;
                }

                // Butler 夜间维护窗口（每日一次）
                let now_local = chrono::Local::now();
                let hour = now_local.hour() as u8;
                let today = now_local.format("%Y-%m-%d").to_string();
                let in_window = is_hour_in_window(
                    hour,
                    settings.butler_start_hour,
                    settings.butler_end_hour,
                );
                if in_window && last_butler_date.as_deref() != Some(today.as_str()) {
                    last_butler_date = Some(today);
                    if settings.butler_backup_db {
                        let _ = handle
                            .run_task("backup_database", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                    if settings.butler_empty_trash {
                        let _ = handle
                            .run_task("empty_trash", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                    if settings.butler_cleanup_thumbs {
                        let _ = handle
                            .run_task("cleanup_thumbs", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                    if settings.butler_optimize_db {
                        let _ = handle
                            .run_task("db_optimize", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                    if settings.butler_refresh_metadata {
                        let _ = handle
                            .run_task("refresh_metadata", &db, &paths, &probe, &events, &sessions, &updater)
                            .await;
                    }
                    if settings.auto_update_enabled && settings.auto_update_install {
                        if let Ok(snap) = updater.check_for_updates(&db, &paths, Some(&events)).await {
                            if snap.update_available && snap.qts.is_qts {
                                if sessions.list_active().is_empty() {
                                    let _ = updater
                                        .start_update(db.clone(), paths.clone(), events.clone(), false)
                                        .await;
                                } else {
                                    tracing::info!("维护窗口发现新版本，但当前有活跃播放会话，跳过自动静默安装");
                                }
                            }
                        }
                    }
                }
            }
        })
    }
}

impl Default for SchedulerHandle {
    fn default() -> Self {
        Self::new()
    }
}

fn is_hour_in_window(hour: u8, start: u8, end: u8) -> bool {
    if start == end {
        return true;
    }
    if start < end {
        hour >= start && hour < end
    } else {
        hour >= start || hour < end
    }
}

pub fn create_database_backup(
    db: &Database,
    paths: &AppPaths,
    keep: u32,
) -> Result<(String, u64, usize), String> {
    let backup_dir = paths
        .db_path
        .parent()
        .unwrap_or(&paths.data_dir)
        .join("backups");
    fs::create_dir_all(&backup_dir).map_err(|e| format!("创建备份目录失败: {e}"))?;
    let fname = format!(
        "qnap-media-hub-{}.db",
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    );
    let dest = backup_dir.join(&fname);
    let size = db.vacuum_into_backup(&dest)?;
    let pruned = prune_old_backups(&backup_dir, keep.clamp(1, 30) as usize);
    Ok((fname, size, pruned))
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupFileInfo {
    pub name: String,
    pub size: u64,
    pub modified_at: String,
}

pub fn list_database_backups(paths: &AppPaths) -> Vec<BackupFileInfo> {
    let backup_dir = paths
        .db_path
        .parent()
        .unwrap_or(&paths.data_dir)
        .join("backups");
    if !backup_dir.is_dir() {
        return Vec::new();
    }
    let mut items_with_mtime: Vec<(std::time::SystemTime, BackupFileInfo)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&backup_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_file() || p.extension().and_then(|s| s.to_str()) != Some("db") {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()).map(|s| s.to_string()) else {
                continue;
            };
            if let Ok(meta) = e.metadata() {
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let modified_at = chrono::DateTime::<chrono::Utc>::from(mtime)
                    .format("%Y-%m-%dT%H:%M:%SZ")
                    .to_string();
                items_with_mtime.push((
                    mtime,
                    BackupFileInfo {
                        name,
                        size: meta.len(),
                        modified_at,
                    },
                ));
            }
        }
    }
    // 按真实修改时间倒序，避免 pre-restore-*.db 按字典序沉底
    items_with_mtime.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.name.cmp(&a.1.name)));
    items_with_mtime.into_iter().map(|(_, it)| it).collect()
}

fn prune_old_backups(dir: &Path, keep: usize) -> usize {
    let mut files: Vec<_> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.path().is_file() && e.path().extension().and_then(|s| s.to_str()) == Some("db"))
            .map(|e| {
                let mtime = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (mtime, e.file_name(), e.path())
            })
            .collect(),
        Err(_) => return 0,
    };
    // 按修改时间升序删除最旧备份，防止 'p' < 'q' 字典序优先误删最新 pre-restore-*.db 快照
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    if files.len() <= keep {
        return 0;
    }
    let to_remove = files.len() - keep;
    let mut removed = 0usize;
    for (_, _, path) in files.into_iter().take(to_remove) {
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn clean_bundles(db: &Database, paths: &AppPaths) -> Result<(usize, usize, u64), String> {
    let refs: HashSet<String> = db.list_all_referenced_image_paths()?;
    let mut canonical_refs = HashSet::new();
    for r in &refs {
        let p = Path::new(r);
        if let Ok(c) = fs::canonicalize(p) {
            canonical_refs.insert(c);
        }
        canonical_refs.insert(p.to_path_buf());
    }

    let mut removed_imgs = 0usize;
    let mut freed = 0u64;
    if paths.images_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&paths.images_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if !canonical_refs.contains(&canon) && !canonical_refs.contains(&p) {
                    let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
                    if fs::remove_file(&p).is_ok() {
                        removed_imgs += 1;
                        freed += sz;
                    }
                }
            }
        }
    }

    let mut removed_tmp = 0usize;
    if paths.tmp_dir.is_dir() {
        let now = SystemTime::now();
        let max_age = Duration::from_secs(24 * 3600);
        if let Ok(entries) = fs::read_dir(&paths.tmp_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                if let Ok(meta) = e.metadata() {
                    if let Ok(mod_t) = meta.modified() {
                        if now.duration_since(mod_t).map(|d| d > max_age).unwrap_or(false) {
                            let sz = meta.len();
                            if fs::remove_file(&p).is_ok() {
                                removed_tmp += 1;
                                freed += sz;
                            }
                        }
                    }
                }
            }
        }
    }

    Ok((removed_imgs, removed_tmp, freed))
}

fn cleanup_old_files(dir: &Path, max_age: Duration) -> usize {
    if !dir.is_dir() {
        return 0;
    }
    let now = SystemTime::now();
    let mut removed = 0usize;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    if let Ok(age) = now.duration_since(modified) {
                        if age > max_age && fs::remove_file(&p).is_ok() {
                            removed += 1;
                        }
                    }
                }
            }
        }
    }
    removed
}

/// 按最旧修改时间（LRU 近似）裁剪目录总大小，超限时回落至上限的 80% 水位。
pub fn enforce_dir_size_limit(dir: &Path, max_bytes: u64) -> (usize, u64) {
    if max_bytes == 0 || !dir.is_dir() {
        return (0, 0);
    }
    let mut files: Vec<(std::path::PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let size = meta.len();
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total_bytes = total_bytes.saturating_add(size);
                files.push((p, size, modified));
            }
        }
    }
    if total_bytes <= max_bytes {
        return (0, 0);
    }
    let target_bytes = max_bytes.saturating_mul(80) / 100;
    files.sort_by_key(|(_, _, modified)| *modified);
    let mut removed = 0usize;
    let mut freed = 0u64;
    for (path, size, _) in files {
        if total_bytes <= target_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(size);
            freed = freed.saturating_add(size);
            removed += 1;
        }
    }
    (removed, freed)
}

#[cfg(test)]
mod backup_order_tests {
    use super::*;

    #[test]
    fn prune_and_list_backups_sort_by_mtime_protecting_newest_pre_restore() {
        let dir = tempfile::tempdir().unwrap();
        let old_regular = dir.path().join("qnap-media-hub-20250101-020000.db");
        fs::write(&old_regular, b"old").unwrap();
        // 停顿确保文件系统修改时间戳可区分
        std::thread::sleep(std::time::Duration::from_millis(50));
        let new_pre_restore = dir.path().join("pre-restore-20260101-120000.db");
        fs::write(&new_pre_restore, b"new").unwrap();

        let paths = AppPaths::from_data_dir(dir.path());
        // list_backups 读取 db_path.parent()/backups，单独构造验证目录
        let backups_dir = paths.db_path.parent().unwrap().join("backups");
        fs::create_dir_all(&backups_dir).unwrap();
        fs::write(backups_dir.join("qnap-media-hub-20250101-020000.db"), b"old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(backups_dir.join("pre-restore-20260101-120000.db"), b"new").unwrap();

        let listed = list_database_backups(&paths);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "pre-restore-20260101-120000.db");

        let removed = prune_old_backups(&backups_dir, 1);
        assert_eq!(removed, 1);
        assert!(backups_dir.join("pre-restore-20260101-120000.db").exists());
        assert!(!backups_dir.join("qnap-media-hub-20250101-020000.db").exists());
    }
}
