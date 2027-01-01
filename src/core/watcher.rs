use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, ModifyKind};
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
    pending_dirs: Arc<Mutex<HashMap<String, HashSet<PathBuf>>>>,
    new_dirs: Arc<Mutex<Vec<PathBuf>>>,
    notify: Arc<tokio::sync::Notify>,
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
            pending_dirs: Arc::new(Mutex::new(HashMap::new())),
            new_dirs: Arc::new(Mutex::new(Vec::new())),
            notify: Arc::new(tokio::sync::Notify::new()),
            debounce,
        }
    }

    pub fn default_watcher() -> Self {
        Self::new(Duration::from_secs(15))
    }

    /// 清理早于或等于指定时间点的防抖标记，保留扫描启动后新产生的真实变更。
    pub fn clear_pending_before(&self, library_id: &str, cutoff: Instant) {
        if let Ok(mut map) = self.pending.lock() {
            if map.get(library_id).map(|&t| t <= cutoff).unwrap_or(false) {
                map.remove(library_id);
                if let Ok(mut dmap) = self.pending_dirs.lock() {
                    dmap.remove(library_id);
                }
            }
        }
    }

    /// 无条件移除指定媒体库的待扫标记（例如用户手动停止当前扫描任务后）。
    pub fn clear_pending(&self, library_id: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(library_id);
        }
        if let Ok(mut dmap) = self.pending_dirs.lock() {
            dmap.remove(library_id);
        }
    }

    /// 记录指定媒体库产生变更，供防抖后台任务合并后触发增量扫描。
    pub fn enqueue_library(&self, library_id: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.insert(library_id.to_string(), Instant::now());
        }
        self.notify.notify_one();
    }

    /// 取出已满足防抖窗口的媒体库 ID 列表（同时返回对应的局部变更目录集合）。
    pub fn take_ready(&self) -> Vec<String> {
        self.take_ready_with_dirs()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    pub fn take_ready_with_dirs(&self) -> Vec<(String, Vec<PathBuf>)> {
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
        if ready.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(ready.len());
        if let Ok(mut dmap) = self.pending_dirs.lock() {
            for lib_id in ready {
                let dirs = dmap
                    .remove(&lib_id)
                    .map(|s| s.into_iter().collect())
                    .unwrap_or_default();
                out.push((lib_id, dirs));
            }
        } else {
            for lib_id in ready {
                out.push((lib_id, Vec::new()));
            }
        }
        out
    }

    fn next_deadline(&self) -> Option<Duration> {
        let map = self.pending.lock().ok()?;
        let now = Instant::now();
        map.values()
            .map(|t| self.debounce.saturating_sub(now.duration_since(*t)))
            .min()
    }

    fn register_pending_new_dirs(&self) {
        let dirs: Vec<PathBuf> = {
            let Ok(mut q) = self.new_dirs.lock() else {
                return;
            };
            if q.is_empty() {
                return;
            }
            std::mem::take(&mut *q)
        };
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let Some(ref mut watcher) = inner.watcher else {
            return;
        };
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let walker = walkdir::WalkDir::new(&dir)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if !e.file_type().is_dir() {
                        return false;
                    }
                    if e.depth() == 0 {
                        return true;
                    }
                    let name = e.file_name().to_string_lossy();
                    !parser::is_ignored_dir_name(&name)
                });
            for entry in walker.filter_map(|e| e.ok()) {
                if let Err(e) = watcher.watch(entry.path(), RecursiveMode::NonRecursive) {
                    let msg = e.to_string();
                    if msg.contains("No space left") || msg.contains("ENOSPC") || msg.contains("Too many open files") {
                        tracing::warn!(error = %msg, "inotify 配额已满，停止动态注册新子目录监听");
                        return;
                    }
                }
            }
        }
    }

    /// 重新根据数据库 `libraries.enable_watch` 与全局 `auto_scan_on_change` 加载监听目录。
    pub fn reload(&self, db: &Database) -> Result<usize, String> {
        let auto_scan_on_change = db
            .get_settings()
            .map(|s| s.auto_scan_on_change)
            .unwrap_or(true);
        let libs = db.list_libraries()?;
        let mut new_roots: HashMap<PathBuf, String> = HashMap::new();
        let mut dirs_to_watch: HashSet<PathBuf> = HashSet::new();

        for lib in libs {
            if !lib.enable_watch && !auto_scan_on_change {
                continue;
            }
            for p in lib.paths {
                let pb = PathBuf::from(&p);
                if pb.is_dir() {
                    let canon = std::fs::canonicalize(&pb).unwrap_or_else(|_| pb.clone());
                    new_roots.insert(canon.clone(), lib.id.clone());
                    if pb != canon {
                        new_roots.insert(pb, lib.id.clone());
                    }
                    dirs_to_watch.insert(canon);
                }
            }
        }

        let roots_for_cb = Arc::new(new_roots.clone());
        let pending_cb = self.pending.clone();
        let pending_dirs_cb = self.pending_dirs.clone();
        let new_dirs_cb = self.new_dirs.clone();
        let notify_cb = self.notify.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let Ok(ev) = res else { return };
                if !is_relevant_event_kind(&ev.kind) {
                    return;
                }
                let mut touched = false;
                for path in ev.paths {
                    if !is_watch_relevant_path(&path, &ev.kind) {
                        continue;
                    }
                    let check_path = resolve_path_with_ancestor(&path);
                    // 同时捕获新建目录与移入目录（mv / IN_MOVED_TO），防止整季剧集移入后漏监听
                    if matches!(
                        ev.kind,
                        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
                    ) && check_path.is_dir()
                    {
                        if let Ok(mut q) = new_dirs_cb.lock() {
                            if q.len() < 256 {
                                q.push(check_path.clone());
                            }
                        }
                        touched = true;
                    }
                    for (root, lib_id) in roots_for_cb.iter() {
                        if check_path.starts_with(root) || path.starts_with(root) {
                            if let Ok(mut map) = pending_cb.lock() {
                                map.insert(lib_id.clone(), Instant::now());
                            }
                            let target_dir = if check_path.is_dir() {
                                check_path.clone()
                            } else {
                                check_path.parent().unwrap_or(root).to_path_buf()
                            };
                            if let Ok(mut dmap) = pending_dirs_cb.lock() {
                                let set = dmap.entry(lib_id.clone()).or_default();
                                if set.len() < 64 {
                                    set.insert(target_dir);
                                }
                            }
                            touched = true;
                            break;
                        }
                    }
                }
                if touched {
                    notify_cb.notify_one();
                }
            },
            Config::default(),
        )
        .map_err(|e| format!("初始化目录监听失败: {e}"))?;

        let mut active_count = 0usize;
        let mut watch_quota_exceeded = false;
        'watch_roots: for dir in dirs_to_watch {
            // 手动遍历并仅按 NonRecursive 注册非系统噪音目录，节省 QNAP inotify 配额并避免唤醒
            let walker = walkdir::WalkDir::new(&dir)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if !e.file_type().is_dir() {
                        return false;
                    }
                    if e.depth() == 0 {
                        return true;
                    }
                    let name = e.file_name().to_string_lossy();
                    !parser::is_ignored_dir_name(&name)
                });
            for entry in walker.filter_map(|e| e.ok()) {
                match watcher.watch(entry.path(), RecursiveMode::NonRecursive) {
                    Ok(()) => active_count += 1,
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("No space left") || msg.contains("ENOSPC") || msg.contains("Too many open files") {
                            tracing::warn!(
                                active_dirs = active_count,
                                error = %msg,
                                "达到系统 inotify 监听上限，已停止继续注册以避免刷屏日志；请调大 fs.inotify.max_user_watches 或依赖定时扫描"
                            );
                            watch_quota_exceeded = true;
                            break 'watch_roots;
                        }
                        tracing::warn!(dir = %entry.path().display(), error = %msg, "监听媒体库目录失败");
                    }
                }
            }
        }
        let _ = watch_quota_exceeded;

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
        let (_tx, rx) = tokio::sync::watch::channel(false);
        drop(self.start_worker_with_shutdown(db, paths, probe, events, rx));
    }

    pub fn start_worker_with_shutdown(
        &self,
        db: Database,
        paths: Arc<AppPaths>,
        probe: ProbeManager,
        events: EventBus,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let watcher = self.clone();
        tokio::spawn(async move {
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let w_for_reg = watcher.clone();
                let _ = tokio::task::spawn_blocking(move || w_for_reg.register_pending_new_dirs())
                    .await;
                let ready = watcher.take_ready_with_dirs();
                if ready.is_empty() {
                    // 事件驱动睡眠：空闲期 0 CPU 唤醒；有待防抖项时精准睡至最近到期点
                    match watcher.next_deadline() {
                        Some(wait) => {
                            let sleep_dur = wait.max(Duration::from_millis(100));
                            tokio::select! {
                                _ = tokio::time::sleep(sleep_dur) => {}
                                _ = watcher.notify.notified() => {}
                                _ = shutdown.changed() => { break; }
                            }
                        }
                        None => {
                            tokio::select! {
                                _ = watcher.notify.notified() => {}
                                _ = shutdown.changed() => { break; }
                            }
                        }
                    }
                    continue;
                }
                let partial_enabled = db
                    .get_settings()
                    .map(|s| s.partial_scan_on_change)
                    .unwrap_or(true);
                for (lib_id, dirs) in ready {
                    if *shutdown.borrow() {
                        return;
                    }
                    if scanner::is_library_scan_active(&paths, &lib_id) {
                        tracing::debug!(library_id = %lib_id, "媒体库扫描仍在运行，延期防抖重扫");
                        watcher.enqueue_library(&lib_id);
                        continue;
                    }
                    let scan_started_at = Instant::now();
                    let use_partial = partial_enabled && !dirs.is_empty() && dirs.len() <= 16;
                    if use_partial {
                        tracing::info!(library_id = %lib_id, dirs = dirs.len(), "目录监听触发局部增量扫描");
                    } else {
                        tracing::info!(library_id = %lib_id, "目录监听触发防抖增量扫描");
                    }
                    let res = if use_partial {
                        scanner::scan_library_dirs_with_probe(
                            &db,
                            &paths,
                            &lib_id,
                            &dirs,
                            Some(&probe),
                            Some(&events),
                        )
                        .await
                    } else {
                        scanner::scan_library_with_probe(
                            &db,
                            &paths,
                            &lib_id,
                            Some(&probe),
                            Some(&events),
                        )
                        .await
                    };
                    match res {
                        Ok(job) => {
                            if job.status == "stopped" {
                                watcher.clear_pending(&lib_id);
                            } else {
                                watcher.clear_pending_before(&lib_id, scan_started_at);
                            }
                            tracing::info!(
                                library_id = %lib_id,
                                status = %job.status,
                                processed = job.processed_files,
                                "监听增量扫描完成"
                            );
                        }
                        Err(_) => {
                            watcher.clear_pending_before(&lib_id, scan_started_at);
                        }
                    }
                }
            }
        })
    }
}

fn resolve_path_with_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    for ancestor in path.ancestors() {
        if ancestor.exists() {
            if let Ok(canon_anc) = std::fs::canonicalize(ancestor) {
                if let Ok(rel) = path.strip_prefix(ancestor) {
                    return canon_anc.join(rel);
                }
            }
            break;
        }
    }
    path.to_path_buf()
}

fn is_relevant_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_))
            | EventKind::Access(AccessKind::Close(AccessMode::Write))
    )
}

fn is_watch_relevant_path(path: &Path, kind: &EventKind) -> bool {
    if should_ignore_path(path) {
        return false;
    }
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        let lower = fname.to_ascii_lowercase();
        if lower == ".plexmatch" || lower == ".plexignore" {
            return true;
        }
        if fname.starts_with('.') {
            return false;
        }
    }
    if parser::has_video_extension(path) {
        return true;
    }
    if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("nfo"))
        .unwrap_or(false)
    {
        return true;
    }
    let is_dir_structural_event = matches!(
        kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    is_dir_structural_event && (path.is_dir() || (!path.exists() && path.extension().is_none()))
}

fn should_ignore_path(path: &Path) -> bool {
    for comp in path.components() {
        let name = comp.as_os_str().to_string_lossy();
        if parser::is_ignored_dir_name(&name) {
            return true;
        }
    }
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        let lower = fname.to_ascii_lowercase();
        if lower == ".ds_store"
            || lower == "thumbs.db"
            || lower.ends_with(".part")
            || lower.ends_with(".tmp")
            || lower.ends_with(".crdownload")
            || lower.ends_with(".!qb")
            || lower.ends_with(".aria2")
        {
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

    #[cfg(unix)]
    #[test]
    fn resolve_path_with_ancestor_handles_deleted_file_in_symlink_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real_dir = tmp.path().join("real_media");
        std::fs::create_dir_all(&real_dir).unwrap();
        let link_dir = tmp.path().join("link_media");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let deleted_file = link_dir.join("Show").join("S01E01.mkv");
        let resolved = resolve_path_with_ancestor(&deleted_file);
        let expected = std::fs::canonicalize(&real_dir)
            .unwrap()
            .join("Show")
            .join("S01E01.mkv");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn reload_watches_libraries_when_auto_scan_on_change_enabled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let media_dir = tmp.path().join("movies");
        std::fs::create_dir_all(&media_dir).unwrap();
        let db = Database::open(&tmp.path().join("test.db")).unwrap();
        db.create_library_full(
            "电影",
            "movies",
            &[media_dir.to_string_lossy().to_string()],
            true,
            false,
            None,
            true,
            false,
            "auto",
            &crate::db::LibraryAgentPrefs::default(),
        )
        .unwrap();

        let w = LibraryWatcher::default_watcher();
        let active = w.reload(&db).unwrap();
        assert!(active >= 1, "global auto_scan_on_change=true should watch libraries");

        let mut s = db.get_settings().unwrap();
        s.auto_scan_on_change = false;
        db.save_settings(&s).unwrap();
        let active_off = w.reload(&db).unwrap();
        assert_eq!(active_off, 0, "should not watch when both global and per-library watch are off");
    }

    #[test]
    fn event_kind_filter_ignores_metadata_and_accepts_content_changes() {
        use notify::event::{CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};

        assert!(is_relevant_event_kind(&EventKind::Create(CreateKind::File)));
        assert!(is_relevant_event_kind(&EventKind::Remove(RemoveKind::File)));
        assert!(is_relevant_event_kind(&EventKind::Modify(ModifyKind::Data(
            DataChange::Content
        ))));
        assert!(is_relevant_event_kind(&EventKind::Modify(ModifyKind::Name(
            RenameMode::Both
        ))));
        assert!(is_relevant_event_kind(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));

        assert!(!is_relevant_event_kind(&EventKind::Modify(
            ModifyKind::Metadata(MetadataKind::Any)
        )));
        assert!(!is_relevant_event_kind(&EventKind::Modify(ModifyKind::Any)));
        assert!(!is_relevant_event_kind(&EventKind::Modify(ModifyKind::Other)));
        assert!(!is_relevant_event_kind(&EventKind::Access(AccessKind::Open(
            AccessMode::Read
        ))));
        assert!(!is_relevant_event_kind(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!is_relevant_event_kind(&EventKind::Any));
        assert!(!is_relevant_event_kind(&EventKind::Other));
    }

    #[test]
    fn path_filter_accepts_media_and_ignores_subtitles_and_temp_files() {
        use notify::event::{CreateKind, DataChange, RemoveKind};
        let create = EventKind::Create(CreateKind::File);
        let remove = EventKind::Remove(RemoveKind::File);
        let modify_data = EventKind::Modify(ModifyKind::Data(DataChange::Content));

        assert!(is_watch_relevant_path(Path::new("/media/Show/S01E01.mkv"), &create));
        assert!(is_watch_relevant_path(Path::new("/media/Show/deleted.mp4"), &remove));
        assert!(is_watch_relevant_path(Path::new("/media/Show/tvshow.nfo"), &modify_data));
        assert!(is_watch_relevant_path(Path::new("/media/Show/.plexmatch"), &create));
        assert!(is_watch_relevant_path(Path::new("/media/Show/.plexignore"), &create));

        let tmp = tempfile::TempDir::new().unwrap();
        let new_dir = tmp.path().join("Season 01");
        std::fs::create_dir_all(&new_dir).unwrap();
        assert!(is_watch_relevant_path(&new_dir, &EventKind::Create(CreateKind::Folder)));
        assert!(!is_watch_relevant_path(&new_dir, &modify_data));
        assert!(is_watch_relevant_path(&tmp.path().join("RemovedSeason"), &remove));

        assert!(!is_watch_relevant_path(Path::new("/media/Show/S01E01.zh.ass"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/Show/S01E01.srt"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/Show/poster.jpg"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/Show/notes.txt"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/Show/download.aria2"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/Show/.hidden.mkv"), &create));
        assert!(!is_watch_relevant_path(Path::new("/media/@Recycle/S01E01.mkv"), &create));
    }

    #[test]
    fn clear_pending_before_preserves_newer_events() {
        let w = LibraryWatcher::new(Duration::from_millis(20));
        w.enqueue_library("lib-1");
        let cutoff = Instant::now();
        w.clear_pending_before("lib-1", cutoff);
        assert!(w.pending.lock().unwrap().is_empty());

        let old_cutoff = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        w.enqueue_library("lib-1");
        w.clear_pending_before("lib-1", old_cutoff);
        assert!(w.pending.lock().unwrap().contains_key("lib-1"));

        w.clear_pending("lib-1");
        assert!(w.pending.lock().unwrap().is_empty());
    }
}
