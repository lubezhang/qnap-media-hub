use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::config::AppPaths;
use crate::core::events::{EventBus, SessionTracker};
use crate::core::probe::ProbeManager;
use crate::core::scanner;
use crate::db::{now_iso, Database};

#[derive(Debug, Clone, Serialize)]
pub struct TaskStatus {
    pub name: String,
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
                description: "定时全库增量扫描（按系统设置周期执行）".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "cleanup_thumbs".to_string(),
                description: "清理超过 30 天未访问的图片缩略图缓存".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "cleanup_sessions".to_string(),
                description: "回收超过 5 分钟无心跳的过期播放会话".to_string(),
                last_run_at: None,
                last_result: None,
            },
            TaskStatus {
                name: "db_optimize".to_string(),
                description: "执行 SQLite PRAGMA optimize 优化查询索引".to_string(),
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

    pub async fn run_task(
        &self,
        name: &str,
        db: &Database,
        paths: &AppPaths,
        probe: &ProbeManager,
        events: &EventBus,
        sessions: &SessionTracker,
    ) -> Result<String, String> {
        let msg = match name {
            "incremental_scan" => {
                let job = scanner::scan_all_libraries_with_probe(db, paths, Some(probe), Some(events)).await?;
                format!(
                    "完成：处理 {} / {} 个文件，失败 {}",
                    job.processed_files, job.total_files, job.failed_count
                )
            }
            "cleanup_thumbs" => {
                let thumbs_dir = paths.images_dir.join("thumbs");
                let removed = cleanup_old_files(&thumbs_dir, Duration::from_secs(30 * 86400));
                format!("已清理 {removed} 个过期缩略图缓存")
            }
            "cleanup_sessions" => {
                let removed = sessions.cleanup_stale(db, 300);
                format!("已回收 {removed} 个超时会话")
            }
            "db_optimize" => {
                db.run_optimize()?;
                "SQLite PRAGMA optimize 完成".to_string()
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
    ) {
        let handle = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            let mut last_scan = Instant::now();
            let mut last_optimize = Instant::now();
            let mut last_session_cleanup = Instant::now();
            let mut last_thumb_cleanup = Instant::now();

            loop {
                ticker.tick().await;

                if last_session_cleanup.elapsed() >= Duration::from_secs(300) {
                    last_session_cleanup = Instant::now();
                    let _ = handle
                        .run_task("cleanup_sessions", &db, &paths, &probe, &events, &sessions)
                        .await;
                }

                if last_thumb_cleanup.elapsed() >= Duration::from_secs(24 * 3600) {
                    last_thumb_cleanup = Instant::now();
                    let _ = handle
                        .run_task("cleanup_thumbs", &db, &paths, &probe, &events, &sessions)
                        .await;
                }

                if last_optimize.elapsed() >= Duration::from_secs(6 * 3600) {
                    last_optimize = Instant::now();
                    let _ = handle
                        .run_task("db_optimize", &db, &paths, &probe, &events, &sessions)
                        .await;
                }

                let interval_min = db
                    .get_settings()
                    .map(|s| s.scan_interval_minutes)
                    .unwrap_or(0);
                if interval_min > 0
                    && last_scan.elapsed() >= Duration::from_secs(interval_min as u64 * 60)
                {
                    last_scan = Instant::now();
                    let _ = handle
                        .run_task("incremental_scan", &db, &paths, &probe, &events, &sessions)
                        .await;
                }
            }
        });
    }
}

impl Default for SchedulerHandle {
    fn default() -> Self {
        Self::new()
    }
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
