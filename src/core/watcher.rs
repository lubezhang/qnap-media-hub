use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::config::AppPaths;
use crate::core::events::EventBus;
use crate::core::probe::ProbeManager;
use crate::core::{parser, scanner};
use crate::db::Database;

#[derive(Clone)]
pub struct LibraryWatcher {
    inner: Arc<Mutex<WatcherInner>>,
    pending: Arc<Mutex<HashMap<String, Instant>>>,
    debounce: Duration,
}

struct WatcherInner {
    watcher: Option<RecommendedWatcher>,
    watched_roots: HashMap<PathBuf, String>,
}

impl LibraryWatcher {
    pub fn new(debounce: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(WatcherInner {
                watcher: None,
                watched_roots: HashMap::new(),
            })),
            pending: Arc::new(Mutex::new(HashMap::new())),
            debounce,
        }
    }

    pub fn default_watcher() -> Self {
        Self::new(Duration::from_secs(30))
    }

    /// 记录指定媒体库产生变更，供防抖后台任务合并后触发增量扫描。
    pub fn enqueue_library(&self, library_id: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.insert(library_id.to_string(), Instant::now());
        }
    }

    /// 取出已满足防抖窗口的媒体库 ID 列表。
    pub fn take_ready(&self) -> Vec<String> {
        let mut ready = Vec::new();
        if let Ok(mut map) = self.pending.lock() {
            let now = Instant::now();
            map.retain(|lib_id, last_t| {
                if now.duration_since(*last_t) >= self.debounce {
                    ready.push(lib_id.clone());
                    false
                } else {
                    true
                }
            });
        }
        ready
    }

    /// 重新根据数据库 `libraries.enable_watch` 加载监听目录。
    pub fn reload(&self, db: &Database) -> Result<usize, String> {
        let libs = db.list_libraries()?;
        let mut new_roots: HashMap<PathBuf, String> = HashMap::new();
        let mut dirs_to_watch: HashSet<PathBuf> = HashSet::new();

        for lib in libs {
            if !lib.enable_watch {
                continue;
            }
            for p in lib.paths {
                let pb = PathBuf::from(&p);
                if pb.is_dir() {
                    let canon = std::fs::canonicalize(&pb).unwrap_or(pb);
                    new_roots.insert(canon.clone(), lib.id.clone());
                    dirs_to_watch.insert(canon);
                }
            }
        }

        let roots_for_cb = Arc::new(new_roots.clone());
        let pending_cb = self.pending.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let Ok(ev) = res else { return };
                match ev.kind {
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) => {}
                    _ => return,
                }
                for path in ev.paths {
                    if should_ignore_path(&path) {
                        continue;
                    }
                    let check_path = std::fs::canonicalize(&path).unwrap_or(path);
                    for (root, lib_id) in roots_for_cb.iter() {
                        if check_path.starts_with(root) {
                            if let Ok(mut map) = pending_cb.lock() {
                                map.insert(lib_id.clone(), Instant::now());
                            }
                            break;
                        }
                    }
                }
            },
            Config::default(),
        )
        .map_err(|e| format!("初始化目录监听失败: {e}"))?;

        let mut active_count = 0usize;
        for dir in dirs_to_watch {
            match watcher.watch(&dir, RecursiveMode::Recursive) {
                Ok(()) => active_count += 1,
                Err(e) => {
                    tracing::warn!(dir = %dir.display(), error = %e, "监听媒体库目录失败");
                }
            }
        }

        if let Ok(mut inner) = self.inner.lock() {
            inner.watched_roots = new_roots;
            inner.watcher = if active_count > 0 { Some(watcher) } else { None };
        }
        tracing::info!(active_dirs = active_count, "已重载实时目录监听配置");
        Ok(active_count)
    }

    pub fn start_worker(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        probe: ProbeManager,
        events: EventBus,
    ) {
        let watcher = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(5));
            loop {
                ticker.tick().await;
                let ready = watcher.take_ready();
                for lib_id in ready {
                    tracing::info!(library_id = %lib_id, "目录监听触发防抖增量扫描");
                    if let Ok(job) =
                        scanner::scan_library_with_probe(&db, &paths, &lib_id, Some(&probe), Some(&events)).await
                    {
                        tracing::info!(
                            library_id = %lib_id,
                            processed = job.processed_files,
                            "监听增量扫描完成"
                        );
                    }
                }
            }
        });
    }
}

fn should_ignore_path(path: &Path) -> bool {
    for comp in path.components() {
        let name = comp.as_os_str().to_string_lossy();
        if parser::is_ignored_dir_name(&name) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_merges_events() {
        let w = LibraryWatcher::new(Duration::from_millis(50));
        w.enqueue_library("lib-1");
        assert!(w.take_ready().is_empty());
        std::thread::sleep(Duration::from_millis(70));
        let ready = w.take_ready();
        assert_eq!(ready, vec!["lib-1".to_string()]);
        assert!(w.take_ready().is_empty());
    }
}
