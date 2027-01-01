use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use tokio::sync::Semaphore;
use walkdir::WalkDir;

static SCAN_REFRESH_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static ACTIVE_SCAN_REGISTRY: OnceLock<Mutex<ActiveScanRegistry>> = OnceLock::new();
static RESCRAPE_COOLDOWN: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
const RESCRAPE_COOLDOWN_WINDOW: Duration = Duration::from_secs(6 * 3600);

fn is_rescrape_in_cooldown(path: &str) -> bool {
    let map = RESCRAPE_COOLDOWN.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut guard) = map.lock() else {
        return false;
    };
    if let Some(&t) = guard.get(path) {
        if t.elapsed() < RESCRAPE_COOLDOWN_WINDOW {
            return true;
        }
        guard.remove(path);
    }
    false
}

fn mark_rescrape_cooldown(path: String) {
    let map = RESCRAPE_COOLDOWN.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = map.lock() {
        if guard.len() > 4096 {
            guard.retain(|_, t| t.elapsed() < RESCRAPE_COOLDOWN_WINDOW);
        }
        guard.insert(path, Instant::now());
    }
}

fn clear_rescrape_cooldown(path: &str) {
    if let Some(map) = RESCRAPE_COOLDOWN.get() {
        if let Ok(mut guard) = map.lock() {
            guard.remove(path);
        }
    }
}

fn needs_episode_reparse_heal(
    lib_type: &str,
    root: &Path,
    file_path: &Path,
    path_str: &str,
    st: &crate::db::LibraryFileScanState,
) -> bool {
    if lib_type != "tvshows"
        || st.item_type != "Episode"
        || st.item_metadata_locked
        || st.split_apart
        || is_rescrape_in_cooldown(path_str)
    {
        return false;
    }
    if !(st.episode_number.is_some_and(parser::is_excluded_ep_number) || st.item_file_count > 1) {
        return false;
    }
    let parsed = parser::parse_episode_path(root, file_path);
    Some(parsed.episode_number) != st.episode_number
        || Some(parsed.season_number) != st.season_number
}

fn scan_refresh_semaphore() -> &'static Arc<Semaphore> {
    SCAN_REFRESH_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(1)))
}

fn active_scan_registry() -> &'static Mutex<ActiveScanRegistry> {
    ACTIVE_SCAN_REGISTRY.get_or_init(|| Mutex::new(ActiveScanRegistry::default()))
}

#[derive(Default)]
struct ActiveScanRegistry {
    by_db: HashMap<String, DbActiveScans>,
}

#[derive(Default)]
struct DbActiveScans {
    all_job_id: Option<i64>,
    libraries: HashMap<String, i64>,
}

/// 同数据库实例内按库/全库去重的扫描占位守卫，释放时自动注销。
pub struct ActiveScanGuard {
    db_key: String,
    library_id: Option<String>,
}

impl ActiveScanGuard {
    pub fn set_job_id(&self, job_id: i64) {
        if let Ok(mut reg) = active_scan_registry().lock() {
            if let Some(entry) = reg.by_db.get_mut(&self.db_key) {
                if let Some(ref lib_id) = self.library_id {
                    if entry.libraries.contains_key(lib_id) {
                        entry.libraries.insert(lib_id.clone(), job_id);
                    }
                } else {
                    entry.all_job_id = Some(job_id);
                }
            }
        }
    }
}

impl Drop for ActiveScanGuard {
    fn drop(&mut self) {
        if let Ok(mut reg) = active_scan_registry().lock() {
            let remove_db = if let Some(entry) = reg.by_db.get_mut(&self.db_key) {
                if let Some(ref lib_id) = self.library_id {
                    entry.libraries.remove(lib_id);
                } else {
                    entry.all_job_id = None;
                }
                entry.all_job_id.is_none() && entry.libraries.is_empty()
            } else {
                false
            };
            if remove_db {
                reg.by_db.remove(&self.db_key);
            }
        }
    }
}

fn db_registry_key(paths: &AppPaths) -> String {
    paths.db_path.to_string_lossy().to_string()
}

pub fn try_reserve_library_scan(
    paths: &AppPaths,
    library_id: &str,
) -> Result<ActiveScanGuard, Option<i64>> {
    let db_key = db_registry_key(paths);
    let mut reg = active_scan_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = reg.by_db.entry(db_key.clone()).or_default();
    if entry.all_job_id.is_some() {
        return Err(entry.all_job_id);
    }
    if let Some(&existing_id) = entry.libraries.get(library_id) {
        return Err(Some(existing_id));
    }
    entry.libraries.insert(library_id.to_string(), 0);
    Ok(ActiveScanGuard {
        db_key,
        library_id: Some(library_id.to_string()),
    })
}

pub fn try_reserve_all_scan(paths: &AppPaths) -> Result<ActiveScanGuard, Option<i64>> {
    let db_key = db_registry_key(paths);
    let mut reg = active_scan_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = reg.by_db.entry(db_key.clone()).or_default();
    if entry.all_job_id.is_some() {
        return Err(entry.all_job_id);
    }
    if let Some(&existing_id) = entry.libraries.values().next() {
        return Err(Some(existing_id));
    }
    entry.all_job_id = Some(0);
    Ok(ActiveScanGuard {
        db_key,
        library_id: None,
    })
}

pub fn is_library_scan_active(paths: &AppPaths, library_id: &str) -> bool {
    let db_key = db_registry_key(paths);
    let Ok(reg) = active_scan_registry().lock() else {
        return false;
    };
    reg.by_db
        .get(&db_key)
        .map(|entry| entry.all_job_id.is_some() || entry.libraries.contains_key(library_id))
        .unwrap_or(false)
}

fn existing_scan_job_or_placeholder(
    db: &Database,
    existing_id: Option<i64>,
    library_id: Option<&str>,
) -> ScanJobRecord {
    if let Some(id) = existing_id.filter(|&id| id > 0) {
        if let Ok(Some(job)) = db.get_scan_job(id) {
            return job;
        }
    }
    ScanJobRecord {
        id: existing_id.unwrap_or(0),
        library_id: library_id.map(str::to_string),
        status: "running".to_string(),
        total_files: 0,
        processed_files: 0,
        matched_count: 0,
        failed_count: 0,
        started_at: now_iso(),
        finished_at: None,
        error_message: None,
    }
}

use crate::config::AppPaths;
use crate::core::events::{EventBus, JobControl, ServerEvent};
use crate::core::plex_agent::{normalized_library_agent, PlexAgentClient};
use crate::core::plexignore::PlexIgnoreRules;
use crate::core::probe::ProbeManager;
use crate::core::public_meta::PublicMetadataClient;
use crate::core::tmdb::{TmdbClient, TmdbSeasonMetadata};
use crate::core::parser;
use crate::db::{now_iso, Database, LibraryRecord, ScanJobRecord};

mod episode;
mod maintenance;
mod movie;
mod other;

pub use maintenance::*;

pub(super) const TICKS_PER_MINUTE: i64 = 60 * 10_000_000;
pub(super) const TICKS_PER_MS: i64 = 10_000;

struct ScanLibOutcome {
    total: i64,
    processed: i64,
    matched: i64,
    failed: i64,
    stopped: bool,
}

struct ScanProgressReporter<'a> {
    db: &'a Database,
    events: Option<&'a EventBus>,
    control: Option<Arc<JobControl>>,
    job_id: i64,
    library_id: Option<String>,
    library_name: Option<String>,
    base_total: i64,
    base_processed: i64,
    base_matched: i64,
    base_failed: i64,
    last_db_flush: Option<Instant>,
    last_event_flush: Option<Instant>,
}

impl<'a> ScanProgressReporter<'a> {
    fn new(
        db: &'a Database,
        events: Option<&'a EventBus>,
        control: Option<Arc<JobControl>>,
        job_id: i64,
        library_id: Option<String>,
        library_name: Option<String>,
    ) -> Self {
        Self {
            db,
            events,
            control,
            job_id,
            library_id,
            library_name,
            base_total: 0,
            base_processed: 0,
            base_matched: 0,
            base_failed: 0,
            last_db_flush: None,
            last_event_flush: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn checkpoint(
        &mut self,
        stage: &str,
        lib_total: i64,
        lib_processed: i64,
        lib_matched: i64,
        lib_failed: i64,
        current_item: Option<&str>,
    ) -> bool {
        let Some(ctrl) = self.control.clone() else {
            return true;
        };
        if ctrl.is_stopped() {
            return false;
        }
        if !ctrl.is_paused() {
            return true;
        }
        let total = self.base_total + lib_total;
        let processed = self.base_processed + lib_processed;
        let matched = self.base_matched + lib_matched;
        let failed = self.base_failed + lib_failed;
        let _ = self
            .db
            .update_scan_job_progress(self.job_id, total, processed, matched, failed);
        let _ = self.db.update_scan_job_status(self.job_id, "paused");
        self.last_db_flush = Some(Instant::now());
        if let Some(ev) = self.events {
            ev.publish(ServerEvent::ScanProgress {
                job_id: Some(self.job_id),
                library_id: self.library_id.clone(),
                library_name: self.library_name.clone(),
                status: "paused".to_string(),
                stage: "paused".to_string(),
                processed,
                total,
                matched,
                failed,
                current_item: current_item.map(str::to_string),
                detail: Some("已暂停（点击继续可恢复刮削）".to_string()),
            });
            self.last_event_flush = Some(Instant::now());
        }
        let keep_going = ctrl.wait_if_paused().await;
        if keep_going {
            let _ = self.db.update_scan_job_status(self.job_id, "running");
            if let Some(ev) = self.events {
                ev.publish(ServerEvent::ScanProgress {
                    job_id: Some(self.job_id),
                    library_id: self.library_id.clone(),
                    library_name: self.library_name.clone(),
                    status: "running".to_string(),
                    stage: stage.to_string(),
                    processed,
                    total,
                    matched,
                    failed,
                    current_item: current_item.map(str::to_string),
                    detail: Some("已恢复扫描刮削…".to_string()),
                });
                self.last_event_flush = Some(Instant::now());
            }
        }
        keep_going
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        stage: &str,
        lib_total: i64,
        lib_processed: i64,
        lib_matched: i64,
        lib_failed: i64,
        current_item: Option<&str>,
        detail: Option<String>,
        force: bool,
    ) {
        let total = self.base_total + lib_total;
        let processed = self.base_processed + lib_processed;
        let matched = self.base_matched + lib_matched;
        let failed = self.base_failed + lib_failed;
        if force
            || self
                .last_db_flush
                .map(|t| t.elapsed() >= Duration::from_millis(300))
                .unwrap_or(true)
        {
            let _ = self
                .db
                .update_scan_job_progress(self.job_id, total, processed, matched, failed);
            self.last_db_flush = Some(Instant::now());
        }
        if self
            .control
            .as_ref()
            .map(|c| c.is_paused())
            .unwrap_or(false)
        {
            return;
        }
        if let Some(ev) = self.events {
            if force
                || self
                    .last_event_flush
                    .map(|t| t.elapsed() >= Duration::from_millis(150))
                    .unwrap_or(true)
            {
                ev.publish(ServerEvent::ScanProgress {
                    job_id: Some(self.job_id),
                    library_id: self.library_id.clone(),
                    library_name: self.library_name.clone(),
                    status: "running".to_string(),
                    stage: stage.to_string(),
                    processed,
                    total,
                    matched,
                    failed,
                    current_item: current_item.map(str::to_string),
                    detail,
                });
                self.last_event_flush = Some(Instant::now());
            }
        }
    }
}

fn find_scan_job_by_id(
    db: &Database,
    job_id: i64,
    fallback: ScanJobRecord,
) -> ScanJobRecord {
    db.list_recent_scan_jobs(20)
        .ok()
        .and_then(|jobs| jobs.into_iter().find(|j| j.id == job_id))
        .unwrap_or(fallback)
}

pub async fn scan_all_libraries_with_probe(
    db: &Database,
    paths: &AppPaths,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    let _guard = match try_reserve_all_scan(paths) {
        Ok(g) => g,
        Err(existing_id) => {
            tracing::info!(existing_job_id = ?existing_id, "已有全库扫描任务运行中，跳过重复创建");
            return Ok(existing_scan_job_or_placeholder(db, existing_id, None));
        }
    };
    let libs = db.list_libraries()?;
    let job_id = db.create_scan_job(None)?;
    _guard.set_job_id(job_id);
    let started_at = now_iso();
    let mut total = 0i64;
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;

    let _ctrl_guard = events.map(|ev| ev.register_job_control(&format!("scan-{job_id}")));
    let mut reporter = ScanProgressReporter::new(
        db,
        events,
        _ctrl_guard.as_ref().map(|g| g.control()),
        job_id,
        None,
        Some("全部媒体库".to_string()),
    );
    reporter.report(
        "discovering",
        0,
        0,
        0,
        0,
        None,
        Some(format!("准备扫描全部媒体库（共 {} 个）…", libs.len())),
        true,
    );

    let mut stopped = false;
    for lib in libs {
        reporter.library_id = Some(lib.id.clone());
        reporter.library_name = Some(lib.name.clone());
        reporter.base_total = total;
        reporter.base_processed = processed;
        reporter.base_matched = matched;
        reporter.base_failed = failed;
        if !reporter.checkpoint("discovering", 0, 0, 0, 0, None).await {
            stopped = true;
            break;
        }
        match scan_single_library_inner(db, paths, &lib, probe, Some(&mut reporter)).await {
            Ok(out) => {
                total += out.total;
                processed += out.processed;
                matched += out.matched;
                failed += out.failed;
                if out.stopped {
                    stopped = true;
                    break;
                }
            }
            Err(e) => {
                tracing::warn!(library = %lib.name, error = %e, "扫描媒体库失败");
                failed += 1;
            }
        }
    }
    let final_status = if stopped { "stopped" } else { "completed" };
    let final_err = if stopped { Some("用户手动停止") } else { None };
    let final_detail = if stopped {
        format!("已手动停止：已处理 {processed} / {total} 个文件，匹配 {matched}，失败 {failed}")
    } else {
        format!("全部扫描刮削完成：共 {total} 个文件，匹配 {matched}，失败 {failed}")
    };
    db.finish_scan_job(job_id, final_status, total, processed, matched, failed, final_err)?;
    if let Some(ev) = events {
        ev.publish(ServerEvent::ScanProgress {
            job_id: Some(job_id),
            library_id: None,
            library_name: Some("全部媒体库".to_string()),
            status: final_status.to_string(),
            stage: final_status.to_string(),
            processed,
            total,
            matched,
            failed,
            current_item: None,
            detail: Some(final_detail),
        });
        ev.publish(ServerEvent::LibraryUpdated { library_id: None });
    }
    Ok(find_scan_job_by_id(
        db,
        job_id,
        ScanJobRecord {
            id: job_id,
            library_id: None,
            status: final_status.to_string(),
            total_files: total,
            processed_files: processed,
            matched_count: matched,
            failed_count: failed,
            started_at,
            finished_at: Some(now_iso()),
            error_message: final_err.map(str::to_string),
        },
    ))
}

pub async fn run_library_scan_job(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    job_id: i64,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    let guard = try_reserve_library_scan(paths, library_id).ok().inspect(|g| {
        g.set_job_id(job_id);
    });
    run_library_scan_job_inner(db, paths, library_id, job_id, probe, events, guard).await
}

pub async fn run_library_scan_job_with_guard(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    job_id: i64,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
    guard: ActiveScanGuard,
) -> Result<ScanJobRecord, String> {
    guard.set_job_id(job_id);
    run_library_scan_job_inner(db, paths, library_id, job_id, probe, events, Some(guard)).await
}

async fn run_library_scan_job_inner(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    job_id: i64,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
    _guard: Option<ActiveScanGuard>,
) -> Result<ScanJobRecord, String> {
    let started_at = now_iso();
    let lib = match db.get_library(library_id)? {
        Some(l) => l,
        None => {
            let msg = "媒体库不存在".to_string();
            let _ = db.finish_scan_job(job_id, "failed", 0, 0, 0, 1, Some(&msg));
            if let Some(ev) = events {
                ev.publish(ServerEvent::ScanProgress {
                    job_id: Some(job_id),
                    library_id: Some(library_id.to_string()),
                    library_name: None,
                    status: "failed".to_string(),
                    stage: "failed".to_string(),
                    processed: 0,
                    total: 0,
                    matched: 0,
                    failed: 1,
                    current_item: None,
                    detail: Some(format!("扫描失败：{msg}")),
                });
            }
            return Err(msg);
        }
    };
    let _ctrl_guard = events.map(|ev| ev.register_job_control(&format!("scan-{job_id}")));
    let mut reporter = ScanProgressReporter::new(
        db,
        events,
        _ctrl_guard.as_ref().map(|g| g.control()),
        job_id,
        Some(lib.id.clone()),
        Some(lib.name.clone()),
    );
    match scan_single_library_inner(db, paths, &lib, probe, Some(&mut reporter)).await {
        Ok(out) => {
            let final_status = if out.stopped { "stopped" } else { "completed" };
            let final_err = if out.stopped { Some("用户手动停止") } else { None };
            let final_detail = if out.stopped {
                format!("已手动停止：已处理 {} / {} 个文件", out.processed, out.total)
            } else {
                format!(
                    "扫描刮削完成：共 {} 个文件，匹配 {}，失败 {}",
                    out.total, out.matched, out.failed
                )
            };
            db.finish_scan_job(
                job_id,
                final_status,
                out.total,
                out.processed,
                out.matched,
                out.failed,
                final_err,
            )?;
            if let Some(ev) = events {
                ev.publish(ServerEvent::ScanProgress {
                    job_id: Some(job_id),
                    library_id: Some(lib.id.clone()),
                    library_name: Some(lib.name.clone()),
                    status: final_status.to_string(),
                    stage: final_status.to_string(),
                    processed: out.processed,
                    total: out.total,
                    matched: out.matched,
                    failed: out.failed,
                    current_item: None,
                    detail: Some(final_detail),
                });
                ev.publish(ServerEvent::LibraryUpdated {
                    library_id: Some(library_id.to_string()),
                });
            }
            Ok(find_scan_job_by_id(
                db,
                job_id,
                ScanJobRecord {
                    id: job_id,
                    library_id: Some(lib.id),
                    status: final_status.to_string(),
                    total_files: out.total,
                    processed_files: out.processed,
                    matched_count: out.matched,
                    failed_count: out.failed,
                    started_at,
                    finished_at: Some(now_iso()),
                    error_message: final_err.map(str::to_string),
                },
            ))
        }
        Err(e) => {
            db.finish_scan_job(job_id, "failed", 0, 0, 0, 1, Some(&e))?;
            if let Some(ev) = events {
                ev.publish(ServerEvent::ScanProgress {
                    job_id: Some(job_id),
                    library_id: Some(lib.id.clone()),
                    library_name: Some(lib.name.clone()),
                    status: "failed".to_string(),
                    stage: "failed".to_string(),
                    processed: 0,
                    total: 0,
                    matched: 0,
                    failed: 1,
                    current_item: None,
                    detail: Some(format!("扫描失败：{e}")),
                });
                ev.emit_alert(
                    db,
                    "error",
                    "scanner",
                    &format!("媒体库「{}」扫描失败", lib.name),
                    Some(&e),
                );
            }
            Err(e)
        }
    }
}

pub async fn scan_library_with_probe(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    if db.get_library(library_id)?.is_none() {
        return Err("媒体库不存在".to_string());
    }
    let guard = match try_reserve_library_scan(paths, library_id) {
        Ok(g) => g,
        Err(existing_id) => {
            tracing::info!(
                library_id,
                existing_job_id = ?existing_id,
                "该媒体库已有扫描任务运行中，跳过重复创建"
            );
            return Ok(existing_scan_job_or_placeholder(db, existing_id, Some(library_id)));
        }
    };
    let job_id = db.create_scan_job(Some(library_id))?;
    run_library_scan_job_with_guard(db, paths, library_id, job_id, probe, events, guard).await
}

async fn scan_single_library_inner(
    db: &Database,
    paths: &AppPaths,
    lib: &LibraryRecord,
    probe: Option<&ProbeManager>,
    mut reporter: Option<&mut ScanProgressReporter<'_>>,
) -> Result<ScanLibOutcome, String> {
    // 暂停等待时释放 SCAN_REFRESH_SEMAPHORE，避免暂停一个库阻塞全站其他库扫描
    let mut _scan_permit = scan_refresh_semaphore()
        .acquire()
        .await
        .map_err(|_| "扫描调度信号量已关闭".to_string())?;
    if let Some(rep) = reporter.as_deref_mut() {
        if rep.control.as_ref().map(|c| c.is_paused()).unwrap_or(false) {
            drop(_scan_permit);
            let keep = rep.checkpoint("discovering", 0, 0, 0, 0, None).await;
            if !keep {
                return Ok(ScanLibOutcome {
                    total: 0,
                    processed: 0,
                    matched: 0,
                    failed: 0,
                    stopped: true,
                });
            }
            _scan_permit = scan_refresh_semaphore()
                .acquire()
                .await
                .map_err(|_| "扫描调度信号量已关闭".to_string())?;
        } else if !rep.checkpoint("discovering", 0, 0, 0, 0, None).await {
            return Ok(ScanLibOutcome {
                total: 0,
                processed: 0,
                matched: 0,
                failed: 0,
                stopped: true,
            });
        }
    }
    let _started_at = now_iso();
    let settings = db.get_settings()?;
    let agent_mode = normalized_library_agent(lib).to_ascii_lowercase();
    let machine_id = db.get_or_create_machine_id();

    let (plex_agent, tmdb, public_meta) = match agent_mode.as_str() {
        crate::core::dict::AGENT_NONE | crate::core::dict::AGENT_LOCAL_MEDIA => (None, None, None),
        crate::core::dict::AGENT_PLEX_MOVIE | crate::core::dict::AGENT_PLEX_SERIES => (
            PlexAgentClient::from_settings(&settings, Some(lib), None, &machine_id),
            None,
            None,
        ),
        crate::core::dict::AGENT_TMDB => (None, TmdbClient::from_settings(&settings), None),
        crate::core::dict::AGENT_PUBLIC => (None, None, Some(PublicMetadataClient::from_settings(&settings))),
        _ => {
            let pa = PlexAgentClient::from_settings(&settings, Some(lib), None, &machine_id);
            let tc = TmdbClient::from_settings(&settings);
            let pm = if pa.is_none() && tc.is_none() && settings.enable_public_fallback {
                Some(PublicMetadataClient::from_settings(&settings))
            } else {
                None
            };
            (pa, tc, pm)
        }
    };
    let disable_nfo = agent_mode == crate::core::dict::AGENT_NONE;
    let allow_local_assets = !disable_nfo && lib.prefer_nfo && settings.prefer_local_assets;
    let col_threshold = lib
        .agent_prefs
        .auto_collection_threshold
        .unwrap_or(settings.min_collection_size);
    let allow_auto_collections =
        settings.auto_collections_enabled && lib.auto_collections && col_threshold > 0;
    let active_probe = if settings.enable_ffprobe {
        probe.filter(|p| p.has_ffprobe())
    } else {
        None
    };

    let mut total = 0i64;
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;
    // series_dir -> (canonical_series_id, tmdb_id, plex_guid)
    let mut seen_series: HashMap<String, (String, Option<String>, Option<String>)> =
        HashMap::new();
    let mut season_cache: HashMap<(String, i32), Option<TmdbSeasonMetadata>> = HashMap::new();
    let mut season_poster_used: HashMap<String, HashSet<String>> = HashMap::new();
    let mut ignore_cache: HashMap<PathBuf, PlexIgnoreRules> = HashMap::new();
    let existing_states = db.list_library_file_scan_states(&lib.id).unwrap_or_default();
    let mut seen_paths: HashSet<String> = HashSet::with_capacity(existing_states.len());
    let mut offline_roots: Vec<String> = Vec::new();

    let custom_ignores: Vec<String> = settings
        .custom_ignore_patterns
        .lines()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();

    if let Some(rep) = reporter.as_deref_mut() {
        rep.report(
            "discovering",
            0,
            0,
            0,
            0,
            None,
            Some(format!("正在扫描「{}」目录发现媒体文件…", lib.name)),
            true,
        );
    }

    // 阶段 1：先收集所有待处理媒体文件，确保总文件数与进度百分比准确
    let mut collected_roots: Vec<(PathBuf, Vec<PathBuf>, HashMap<PathBuf, usize>)> = Vec::new();
    for root_str in &lib.paths {
        if let Some(rep) = reporter.as_deref_mut() {
            if !rep.checkpoint("discovering", total, 0, 0, 0, None).await {
                return Ok(ScanLibOutcome {
                    total,
                    processed: 0,
                    matched: 0,
                    failed: 0,
                    stopped: true,
                });
            }
        }
        let root = Path::new(root_str);
        if !root.is_dir() {
            tracing::warn!(path = %root_str, "媒体库目录不存在或不可读（疑似挂盘离线），本次跳过 stale 清理");
            offline_roots.push(root_str.clone());
            continue;
        }
        let root_buf = root.to_path_buf();
        let lib_type = lib.collection_type.clone();
        let custom_pats = custom_ignores.clone();
        let mut walk_ignore_cache = std::mem::take(&mut ignore_cache);
        let (files, next_cache) = tokio::task::spawn_blocking(move || {
            let root_ignore = PlexIgnoreRules::load_for_dir(&root_buf, &root_buf);
            let match_custom = |p: &Path| -> bool {
                if custom_pats.is_empty() {
                    return false;
                }
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let s = p.to_string_lossy().to_ascii_lowercase();
                custom_pats.iter().any(|pat| {
                    let pat_clean = pat.trim_matches('*');
                    if pat_clean.is_empty() {
                        return false;
                    }
                    name.contains(pat_clean) || s.contains(pat_clean)
                })
            };
            let found: Vec<PathBuf> = WalkDir::new(&root_buf)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if e.file_type().is_dir() {
                        if e.depth() == 0 {
                            return true;
                        }
                        let name = e.file_name().to_string_lossy();
                        if parser::is_ignored_dir_name(&name) {
                            return false;
                        }
                        if root_ignore.is_dir_ignored(e.path()) {
                            return false;
                        }
                        if match_custom(e.path()) {
                            return false;
                        }
                    }
                    true
                })
                .filter_map(|e| e.ok())
                .filter(|e| {
                    if !e.file_type().is_file() || !parser::is_video_file(e.path()) {
                        return false;
                    }
                    if match_custom(e.path()) {
                        return false;
                    }
                    let dir = e.path().parent().unwrap_or(&root_buf);
                    let rules = walk_ignore_cache
                        .entry(dir.to_path_buf())
                        .or_insert_with(|| PlexIgnoreRules::load_for_dir(&root_buf, dir));
                    !rules.is_file_ignored(e.path())
                })
                .filter(|e| {
                    if lib_type != "tvshows" && lib_type != "other" {
                        let fname = e
                            .path()
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        if parser::looks_like_episode_filename(fname) {
                            tracing::debug!(file = %e.path().display(), "电影库跳过疑似剧集文件");
                            return false;
                        }
                    }
                    true
                })
                .map(|e| e.into_path())
                .collect();
            (found, walk_ignore_cache)
        })
        .await
        .unwrap_or_else(|_| (Vec::new(), HashMap::new()));
        ignore_cache = next_cache;

        // 预先统计电影目录下文件数量（用于跳过误放的剧集文件与单电影目录名覆盖）
        let mut dir_counts: HashMap<PathBuf, usize> = HashMap::new();
        for fp in &files {
            if let Some(d) = fp.parent() {
                *dir_counts.entry(d.to_path_buf()).or_insert(0) += 1;
            }
        }
        total += files.len() as i64;
        collected_roots.push((root.to_path_buf(), files, dir_counts));
    }

    if let Some(rep) = reporter.as_deref_mut() {
        let msg = if total > 0 {
            format!("已发现 {total} 个媒体文件，开始刮削元数据…")
        } else {
            "未发现待处理的媒体文件".to_string()
        };
        rep.report("scraping", total, 0, 0, 0, None, Some(msg), true);
    }

    // 阶段 2：逐文件处理与刮削，并实时上报进度
    let mut stopped = false;
    let mut healed_any = false;
    'outer: for (root, files, dir_counts) in collected_roots {
        for file_path in files {
            let fname = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if let Some(rep) = reporter.as_deref_mut() {
                if rep.control.as_ref().map(|c| c.is_paused()).unwrap_or(false) {
                    drop(_scan_permit);
                    let keep = rep
                        .checkpoint("scraping", total, processed, matched, failed, Some(&fname))
                        .await;
                    if !keep {
                        stopped = true;
                        break 'outer;
                    }
                    _scan_permit = scan_refresh_semaphore()
                        .acquire()
                        .await
                        .map_err(|_| "扫描调度信号量已关闭".to_string())?;
                } else if !rep
                    .checkpoint("scraping", total, processed, matched, failed, Some(&fname))
                    .await
                {
                    stopped = true;
                    break 'outer;
                }
            }
            let mut force_rescrape = false;
            let mut reparse_old_item_id: Option<String> = None;
            let path_str = file_path.to_string_lossy().to_string();
            seen_paths.insert(path_str.clone());
            if let Ok((_, _, fp)) = file_stat(&file_path) {
                if let Some(st) = existing_states.get(&path_str) {
                    if st.fingerprint == fp {
                        let raw_title =
                            crate::core::nfo::looks_like_raw_filename_title(&st.item_title)
                                || st
                                    .series_title
                                    .as_deref()
                                    .map(crate::core::nfo::looks_like_raw_filename_title)
                                    .unwrap_or(false);
                        let needs_title_heal = !st.metadata_locked
                            && !st.split_apart
                            && lib.collection_type != "other"
                            && raw_title
                            && !is_rescrape_in_cooldown(&path_str);
                        let needs_episode_reparse = needs_episode_reparse_heal(
                            &lib.collection_type,
                            &root,
                            &file_path,
                            &path_str,
                            st,
                        );
                        if !needs_title_heal && !needs_episode_reparse {
                            processed += 1;
                            matched += 1;
                            if let Some(rep) = reporter.as_deref_mut() {
                                rep.report(
                                    "scraping",
                                    total,
                                    processed,
                                    matched,
                                    failed,
                                    Some(&fname),
                                    Some(format!("跳过未变更文件：{fname}")),
                                    false,
                                );
                            }
                            continue;
                        }
                        force_rescrape = true;
                        healed_any = true;
                        if needs_episode_reparse {
                            reparse_old_item_id = Some(st.item_id.clone());
                        }
                    }
                }
            }
            if let Some(rep) = reporter.as_deref_mut() {
                rep.report(
                    "scraping",
                    total,
                    processed,
                    matched,
                    failed,
                    Some(&fname),
                    Some(format!("正在刮削：{fname}")),
                    true,
                );
            }
            let res = if lib.collection_type == "tvshows" {
                episode::process_episode(
                    db,
                    paths,
                    lib,
                    &root,
                    &file_path,
                    allow_local_assets,
                    plex_agent.as_ref(),
                    tmdb.as_ref(),
                    public_meta.as_ref(),
                    active_probe,
                    &mut seen_series,
                    &mut season_cache,
                    &mut season_poster_used,
                    force_rescrape,
                )
                .await
            } else if lib.collection_type == "other" {
                other::process_other_video(db, lib, &file_path, active_probe).await
            } else {
                let dir_file_count = file_path
                    .parent()
                    .and_then(|d| dir_counts.get(d))
                    .copied()
                    .unwrap_or(1);
                movie::process_movie(
                    db,
                    paths,
                    lib,
                    &file_path,
                    dir_file_count,
                    allow_local_assets,
                    allow_auto_collections,
                    plex_agent.as_ref(),
                    tmdb.as_ref(),
                    public_meta.as_ref(),
                    active_probe,
                    force_rescrape,
                )
                .await
            };
            processed += 1;
            match res {
                Ok(is_matched) => {
                    if is_matched {
                        matched += 1;
                        let unchanged_after_reparse = reparse_old_item_id
                            .as_deref()
                            .is_some_and(|old_id| {
                                db.get_media_file_by_path(&path_str)
                                    .ok()
                                    .flatten()
                                    .is_some_and(|mf| mf.item_id == old_id)
                            });
                        if unchanged_after_reparse {
                            mark_rescrape_cooldown(path_str.clone());
                        } else {
                            clear_rescrape_cooldown(&path_str);
                        }
                    } else if force_rescrape {
                        mark_rescrape_cooldown(path_str.clone());
                    }
                }
                Err(e) => {
                    failed += 1;
                    if force_rescrape {
                        mark_rescrape_cooldown(path_str.clone());
                    }
                    tracing::warn!(file = %file_path.display(), error = %e, "处理媒体文件失败");
                }
            }
            if let Some(rep) = reporter.as_deref_mut() {
                rep.report(
                    "scraping",
                    total,
                    processed,
                    matched,
                    failed,
                    Some(&fname),
                    Some(format!("已完成：{fname}")),
                    true,
                );
            }
        }
    }

    // 用户中途停止时绝不执行清理/回收站标记/去重，防止未遍历的文件被误判缺失
    if stopped {
        return Ok(ScanLibOutcome {
            total,
            processed,
            matched,
            failed,
            stopped: true,
        });
    }

    // 挂盘离线保护：任一配置根目录不可访问时，严禁执行失效清理或清空回收站
    if !offline_roots.is_empty() {
        let joined = offline_roots.join(", ");
        tracing::warn!(library = %lib.name, offline = %joined, "媒体库存在离线目录，已跳过 stale 清理以防误删整库");
        if let Some(ev) = reporter.as_deref_mut().and_then(|r| r.events) {
            ev.emit_alert(
                db,
                "warn",
                "scanner",
                &format!("媒体库「{}」目录离线，已跳过失效清理", lib.name),
                Some(&format!("离线目录：{joined}")),
            );
        }
        return Ok(ScanLibOutcome {
            total,
            processed,
            matched,
            failed,
            stopped: false,
        });
    }

    // 仅在存在回收站条目时尝试恢复本次重现的文件
    if db.count_trashed_items(Some(&lib.id)).unwrap_or(0) > 0 {
        let restored = db.restore_trashed_items_in_library(&lib.id, &seen_paths)?;
        if restored > 0 {
            tracing::info!(library = %lib.name, restored, "已恢复重新出现的媒体条目");
        }
    }

    let stale_paths: Vec<String> = existing_states
        .keys()
        .filter(|p| !seen_paths.contains(*p))
        .cloned()
        .collect();

    if !stale_paths.is_empty() {
        if let Some(rep) = reporter {
            rep.report(
                "cleaning",
                total,
                processed,
                matched,
                failed,
                None,
                Some("正在整理媒体库记录…".to_string()),
                true,
            );
        }
        // 大规模消失熔断：单次待清理 >50% 且总数 >20 时强制降级为移入回收站，禁止永久删除
        let mass_missing = existing_states.len() > 20 && stale_paths.len() * 2 > existing_states.len();
        if settings.auto_empty_trash && !mass_missing {
            let pruned = db.prune_stale_files_by_paths(&lib.id, &stale_paths)?;
            if pruned > 0 {
                tracing::info!(library = %lib.name, pruned, "已清理失效媒体文件记录");
            }
        } else {
            if mass_missing && settings.auto_empty_trash {
                tracing::warn!(
                    library = %lib.name,
                    stale = stale_paths.len(),
                    total = existing_states.len(),
                    "检测到单次消失文件超过 50%，已降级为移入回收站保护数据"
                );
            }
            let trashed = db.mark_stale_files_trashed_by_paths(&lib.id, &stale_paths)?;
            if trashed > 0 {
                tracing::info!(library = %lib.name, trashed, "已将缺失媒体标记至回收站");
            }
        }
    }

    // 仅在本次存在新增/变更/删除/自愈文件或同目录存在分裂剧集时才执行去重与 passive checkpoint，空跑增量扫描零写入
    let had_changes = healed_any
        || !stale_paths.is_empty()
        || seen_paths.iter().any(|p| !existing_states.contains_key(p))
        || processed != matched
        || total != existing_states.len() as i64;
    let has_dup_series = !had_changes
        && lib.collection_type == "tvshows"
        && db.has_same_dir_series_duplicates(&lib.id).unwrap_or(false);
    if had_changes || has_dup_series {
        match db.deduplicate_library_items(&lib.id) {
            Ok(merged) if merged > 0 => {
                tracing::info!(library = %lib.name, merged, "已自动合并同库重复影视条目");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(library = %lib.name, error = %e, "自动合并重复影视条目失败");
            }
        }
        db.checkpoint_passive();
    }
    Ok(ScanLibOutcome {
        total,
        processed,
        matched,
        failed,
        stopped: false,
    })
}

/// 局部目录增量扫描（供 `watcher` 在 `partial_scan_on_change` 开启时避免全库 WalkDir）。
/// 按路径规范化并严格校验目标路径是否位于媒体库根目录内（拒绝 `..` 越权）。
/// 若目标路径在磁盘上存在且为普通文件，会自动收敛到其父目录。
pub fn resolve_library_scan_paths(
    lib: &LibraryRecord,
    raw_paths: &[String],
) -> Result<Vec<PathBuf>, String> {
    if raw_paths.is_empty() {
        return Err("请至少提供一个待扫描路径".to_string());
    }
    let lib_roots: Vec<PathBuf> = lib
        .paths
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)))
        .collect();
    if lib_roots.is_empty() {
        return Err("媒体库未配置根目录".to_string());
    }

    let mut out = Vec::new();
    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = Path::new(trimmed);
        if candidate
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("路径不允许包含 '..'".to_string());
        }
        let resolved = if candidate.exists() {
            let canon = std::fs::canonicalize(candidate)
                .map_err(|e| format!("无法解析路径 {trimmed}: {e}"))?;
            if canon.is_file() {
                canon.parent().map(Path::to_path_buf).unwrap_or(canon)
            } else {
                canon
            }
        } else {
            // 文件或目录已被删除：词法规范化，若末段带视频扩展名则取其父目录
            let mut clean = PathBuf::new();
            for comp in candidate.components() {
                if !matches!(comp, std::path::Component::CurDir) {
                    clean.push(comp.as_os_str());
                }
            }
            if parser::has_video_extension(&clean) {
                clean.parent().map(Path::to_path_buf).unwrap_or(clean)
            } else {
                clean
            }
        };

        let in_lib = lib_roots.iter().any(|r| resolved.starts_with(r));
        if !in_lib {
            return Err(format!("目标路径不在媒体库「{}」目录范围内: {trimmed}", lib.name));
        }
        if !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    if out.is_empty() {
        return Err("请至少提供一个有效的待扫描路径".to_string());
    }
    Ok(out)
}

pub(super) fn sync_item_local_extras(
    db: &Database,
    lib_id: &str,
    item_id: &str,
    media_dir: &Path,
    video_stem: Option<&str>,
    exclusive_dir: bool,
) {
    let detect = db
        .get_settings()
        .map(|s| s.detect_local_extras)
        .unwrap_or(true);
    if !detect {
        return;
    }
    let found = parser::discover_local_extras(media_dir, video_stem, exclusive_dir);
    let now = now_iso();
    let records: Vec<crate::db::MediaExtraRecord> = found
        .into_iter()
        .map(|ex| {
            let p_str = ex.path.to_string_lossy().to_string();
            crate::db::MediaExtraRecord {
                id: format!("extra_{}", crate::db::stable_id(&format!("extra:{p_str}"))),
                item_id: item_id.to_string(),
                library_id: lib_id.to_string(),
                extra_type: ex.extra_type,
                title: ex.title,
                path: p_str,
                size: ex.size,
                mtime_ms: ex.mtime_ms,
                container: ex.container,
                updated_at: now.clone(),
            }
        })
        .collect();
    let _ = db.replace_media_extras_for_item(item_id, lib_id, &records);
}

pub async fn scan_library_dirs_with_probe(
    db: &Database,
    paths: &AppPaths,
    library_id: &str,
    target_dirs: &[PathBuf],
    probe: Option<&ProbeManager>,
    events: Option<&EventBus>,
) -> Result<ScanJobRecord, String> {
    if target_dirs.is_empty() {
        return scan_library_with_probe(db, paths, library_id, probe, events).await;
    }
    let Some(lib) = db.get_library(library_id)? else {
        return Err("媒体库不存在".to_string());
    };
    let guard = match try_reserve_library_scan(paths, library_id) {
        Ok(g) => g,
        Err(existing_id) => {
            return Ok(existing_scan_job_or_placeholder(db, existing_id, Some(library_id)));
        }
    };
    let job_id = db.create_scan_job(Some(library_id))?;
    guard.set_job_id(job_id);
    let started_at = now_iso();
    let mut processed = 0i64;
    let mut matched = 0i64;
    let mut failed = 0i64;
    let mut seen_in_dirs: HashSet<String> = HashSet::new();
    let mut candidate_files: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut existing_in_dirs: Vec<String> = Vec::new();

    let settings = db.get_settings().unwrap_or_default();
    // 保留配置原始路径与规范化路径映射：用 canonicalize 做越权边界校验，再映射回配置前缀，
    // 避免 QNAP /share/<Share> -> /share/CACHEDEV1_DATA/<Share> 软链导致局部扫描与全库扫描路径不一致。
    let resolve_with_ancestor = |p: &Path| -> PathBuf {
        if let Ok(c) = std::fs::canonicalize(p) {
            return c;
        }
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cur = p.to_path_buf();
        while let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
            if !cur.pop() {
                break;
            }
            if let Ok(mut base) = std::fs::canonicalize(&cur) {
                for seg in tail.into_iter().rev() {
                    base.push(seg);
                }
                return base;
            }
        }
        p.to_path_buf()
    };
    let lib_roots: Vec<(PathBuf, PathBuf)> = lib
        .paths
        .iter()
        .map(|p| {
            let orig = PathBuf::from(p);
            let canon = std::fs::canonicalize(&orig).unwrap_or_else(|_| orig.clone());
            (orig, canon)
        })
        .collect();
    let valid_dirs: Vec<(PathBuf, PathBuf)> = target_dirs
        .iter()
        .filter_map(|d| {
            let canon = resolve_with_ancestor(d);
            let (orig_root, canon_root) = lib_roots
                .iter()
                .find(|(orig, cr)| canon.starts_with(cr) || d.starts_with(orig))?;
            let mapped_dir = if let Ok(rel) = canon.strip_prefix(canon_root) {
                if rel.as_os_str().is_empty() {
                    orig_root.clone()
                } else {
                    orig_root.join(rel)
                }
            } else if let Ok(rel) = d.strip_prefix(orig_root) {
                if rel.as_os_str().is_empty() {
                    orig_root.clone()
                } else {
                    orig_root.join(rel)
                }
            } else {
                return None;
            };
            Some((orig_root.clone(), mapped_dir))
        })
        .collect();

    if valid_dirs.is_empty() {
        drop(guard);
        db.finish_scan_job(
            job_id,
            "failed",
            0,
            0,
            0,
            0,
            Some("目标路径不在媒体库目录范围内"),
        )?;
        return Err("目标路径不在媒体库目录范围内".to_string());
    }

    let custom_ignores: Vec<String> = settings
        .custom_ignore_patterns
        .lines()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();
    let existing_states = db.list_library_file_scan_states(&lib.id).unwrap_or_default();
    let mut dir_exists_any = false;
    for (root, dir) in &valid_dirs {
        if !dir.is_dir() {
            // 若目标路径恰好等于媒体库根目录且不可读，疑似挂盘离线，跳过 stale 清理防误删
            if dir == root {
                tracing::warn!(path = %dir.display(), "局部扫描检测到媒体库根目录不可读（疑似挂盘离线），跳过 stale 清理");
                continue;
            }
            let prefix = dir.to_string_lossy().to_string();
            for p in existing_states.keys() {
                if p == &prefix || p.starts_with(&format!("{prefix}/")) {
                    existing_in_dirs.push(p.clone());
                }
            }
            continue;
        }
        dir_exists_any = true;
        let dir_prefix = dir.to_string_lossy().to_string();
        for p in existing_states.keys() {
            if Path::new(p).parent() == Some(dir.as_path()) || p.starts_with(&format!("{dir_prefix}/")) {
                existing_in_dirs.push(p.clone());
            }
        }
        let walk_dir = dir.clone();
        let walk_root = root.clone();
        let lib_type = lib.collection_type.clone();
        let custom_pats = custom_ignores.clone();
        let found = tokio::task::spawn_blocking(move || {
            let root_ignore = PlexIgnoreRules::load_for_dir(&walk_root, &walk_root);
            let mut walk_ignore_cache: HashMap<PathBuf, PlexIgnoreRules> = HashMap::new();
            let match_custom = |p: &Path| -> bool {
                if custom_pats.is_empty() {
                    return false;
                }
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let s = p.to_string_lossy().to_ascii_lowercase();
                custom_pats.iter().any(|pat| {
                    let pat_clean = pat.trim_matches('*');
                    !pat_clean.is_empty() && (name.contains(pat_clean) || s.contains(pat_clean))
                })
            };
            let mut files: Vec<PathBuf> = WalkDir::new(&walk_dir)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if e.file_type().is_dir() && e.depth() > 0 {
                        let name = e.file_name().to_string_lossy();
                        if parser::is_ignored_dir_name(&name)
                            || root_ignore.is_dir_ignored(e.path())
                            || match_custom(e.path())
                        {
                            return false;
                        }
                    }
                    true
                })
                .filter_map(Result::ok)
                .filter(|e| {
                    if !e.file_type().is_file()
                        || match_custom(e.path())
                        || !parser::is_video_file(e.path())
                    {
                        return false;
                    }
                    let fdir = e.path().parent().unwrap_or(&walk_root);
                    let rules = walk_ignore_cache
                        .entry(fdir.to_path_buf())
                        .or_insert_with(|| PlexIgnoreRules::load_for_dir(&walk_root, fdir));
                    if rules.is_file_ignored(e.path()) {
                        return false;
                    }
                    if lib_type != "tvshows" && lib_type != "other" {
                        let fname = e
                            .path()
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        if parser::looks_like_episode_filename(fname) {
                            tracing::debug!(file = %e.path().display(), "局部扫描电影库跳过疑似剧集文件");
                            return false;
                        }
                    }
                    true
                })
                .map(|e| e.into_path())
                .collect();
            files.sort();
            files
        })
        .await
        .unwrap_or_default();
        for fp in found {
            candidate_files.push((root.clone(), fp));
        }
    }

    if !dir_exists_any && existing_in_dirs.is_empty() {
        db.finish_scan_job(job_id, "completed", 0, 0, 0, 0, None)?;
        return Ok(find_scan_job_by_id(
            db,
            job_id,
            ScanJobRecord {
                id: job_id,
                library_id: Some(lib.id),
                status: "completed".to_string(),
                total_files: 0,
                processed_files: 0,
                matched_count: 0,
                failed_count: 0,
                started_at,
                finished_at: Some(now_iso()),
                error_message: None,
            },
        ));
    }

    let _permit = scan_refresh_semaphore()
        .acquire()
        .await
        .map_err(|_| "扫描调度信号量已关闭".to_string())?;
    let agent_mode = normalized_library_agent(&lib).to_ascii_lowercase();
    let machine_id = db.get_or_create_machine_id();
    let (plex_agent, tmdb, public_meta) = match agent_mode.as_str() {
        crate::core::dict::AGENT_NONE | crate::core::dict::AGENT_LOCAL_MEDIA => (None, None, None),
        crate::core::dict::AGENT_PLEX_MOVIE | crate::core::dict::AGENT_PLEX_SERIES => (
            PlexAgentClient::from_settings(&settings, Some(&lib), None, &machine_id),
            None,
            None,
        ),
        crate::core::dict::AGENT_TMDB => (None, TmdbClient::from_settings(&settings), None),
        crate::core::dict::AGENT_PUBLIC => {
            (None, None, Some(PublicMetadataClient::from_settings(&settings)))
        }
        _ => {
            let pa = PlexAgentClient::from_settings(&settings, Some(&lib), None, &machine_id);
            let tc = TmdbClient::from_settings(&settings);
            let pm = if pa.is_none() && tc.is_none() && settings.enable_public_fallback {
                Some(PublicMetadataClient::from_settings(&settings))
            } else {
                None
            };
            (pa, tc, pm)
        }
    };
    let disable_nfo = agent_mode == crate::core::dict::AGENT_NONE;
    let allow_local_assets = !disable_nfo && lib.prefer_nfo && settings.prefer_local_assets;
    let col_threshold = lib
        .agent_prefs
        .auto_collection_threshold
        .unwrap_or(settings.min_collection_size);
    let allow_auto_collections =
        settings.auto_collections_enabled && lib.auto_collections && col_threshold > 0;
    let active_probe = if settings.enable_ffprobe {
        probe.filter(|p| p.has_ffprobe())
    } else {
        None
    };

    let mut dir_counts: HashMap<PathBuf, usize> = HashMap::new();
    for (_, fp) in &candidate_files {
        if let Some(p) = fp.parent() {
            *dir_counts.entry(p.to_path_buf()).or_insert(0) += 1;
        }
    }
    let mut seen_series: HashMap<String, (String, Option<String>, Option<String>)> = HashMap::new();
    let mut season_cache: HashMap<(String, i32), Option<TmdbSeasonMetadata>> = HashMap::new();
    let mut season_poster_used: HashMap<String, HashSet<String>> = HashMap::new();
    let total: i64 = candidate_files.len() as i64;
    let mut healed_any = false;
    for (root, file_path) in candidate_files {
        let p_str = file_path.to_string_lossy().to_string();
        seen_in_dirs.insert(p_str.clone());
        let mut force_rescrape = false;
        let mut reparse_old_item_id: Option<String> = None;
        if let Ok((_, _, fp)) = file_stat(&file_path) {
            if let Some(st) = existing_states.get(&p_str) {
                if st.fingerprint == fp {
                    let needs_episode_reparse = needs_episode_reparse_heal(
                        &lib.collection_type,
                        &root,
                        &file_path,
                        &p_str,
                        st,
                    );
                    if !needs_episode_reparse {
                        let _ = db.touch_media_file_seen(&p_str, &now_iso());
                        processed += 1;
                        matched += 1;
                        continue;
                    }
                    force_rescrape = true;
                    healed_any = true;
                    reparse_old_item_id = Some(st.item_id.clone());
                }
            }
        }
        let res = if lib.collection_type == "tvshows" {
            episode::process_episode(
                db,
                paths,
                &lib,
                &root,
                &file_path,
                allow_local_assets,
                plex_agent.as_ref(),
                tmdb.as_ref(),
                public_meta.as_ref(),
                active_probe,
                &mut seen_series,
                &mut season_cache,
                &mut season_poster_used,
                force_rescrape,
            )
            .await
        } else if lib.collection_type == "other" {
            other::process_other_video(db, &lib, &file_path, active_probe).await
        } else {
            let dir_file_count = file_path
                .parent()
                .and_then(|d| dir_counts.get(d))
                .copied()
                .unwrap_or(1);
            movie::process_movie(
                db,
                paths,
                &lib,
                &file_path,
                dir_file_count,
                allow_local_assets,
                allow_auto_collections,
                plex_agent.as_ref(),
                tmdb.as_ref(),
                public_meta.as_ref(),
                active_probe,
                false,
            )
            .await
        };
        processed += 1;
        match res {
            Ok(true) => {
                matched += 1;
                let unchanged_after_reparse = reparse_old_item_id
                    .as_deref()
                    .is_some_and(|old_id| {
                        db.get_media_file_by_path(&p_str)
                            .ok()
                            .flatten()
                            .is_some_and(|mf| mf.item_id == old_id)
                    });
                if unchanged_after_reparse {
                    mark_rescrape_cooldown(p_str.clone());
                } else if force_rescrape {
                    clear_rescrape_cooldown(&p_str);
                }
            }
            Ok(false) => {
                if force_rescrape {
                    mark_rescrape_cooldown(p_str.clone());
                }
            }
            Err(e) => {
                failed += 1;
                if force_rescrape {
                    mark_rescrape_cooldown(p_str.clone());
                }
                tracing::warn!(file = %file_path.display(), error = %e, "局部扫描处理文件失败");
            }
        }
    }

    if !seen_in_dirs.is_empty() {
        let _ = db.restore_trashed_items_in_library(&lib.id, &seen_in_dirs);
    }

    let stale_paths: Vec<String> = existing_in_dirs
        .into_iter()
        .filter(|p| !seen_in_dirs.contains(p))
        .collect();
    if !stale_paths.is_empty() {
        if settings.auto_empty_trash {
            let _ = db.prune_stale_files_by_paths(&lib.id, &stale_paths);
        } else {
            let _ = db.mark_stale_files_trashed_by_paths(&lib.id, &stale_paths);
        }
    }
    if healed_any
        || (lib.collection_type == "tvshows"
            && db.has_same_dir_series_duplicates(&lib.id).unwrap_or(false))
    {
        let _ = db.deduplicate_library_items(&lib.id);
    }
    db.checkpoint_passive();
    db.finish_scan_job(job_id, "completed", total, processed, matched, failed, None)?;
    if let Some(ev) = events {
        ev.publish(ServerEvent::LibraryUpdated {
            library_id: Some(lib.id.clone()),
        });
    }
    Ok(find_scan_job_by_id(
        db,
        job_id,
        ScanJobRecord {
            id: job_id,
            library_id: Some(lib.id),
            status: "completed".to_string(),
            total_files: total,
            processed_files: processed,
            matched_count: matched,
            failed_count: failed,
            started_at,
            finished_at: Some(now_iso()),
            error_message: None,
        },
    ))
}

pub(super) fn file_stat(path: &Path) -> Result<(i64, i64, String), String> {
    let meta = fs::metadata(path).map_err(|e| format!("读取文件元数据失败: {e}"))?;
    let size = meta.len() as i64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let fp = format!("{size}:{mtime_ms}");
    Ok((size, mtime_ms, fp))
}


#[allow(clippy::too_many_arguments)]
pub(super) async fn build_streams_with_optional_probe(
    video_path: &Path,
    container: &str,
    hint_w: Option<i32>,
    hint_h: Option<i32>,
    hint_vc: Option<&str>,
    hint_vr: Option<&str>,
    hint_bd: Option<i32>,
    hint_ac: Option<&str>,
    hint_ch: Option<i32>,
    probe: Option<&ProbeManager>,
) -> (
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<i32>,
    String,
    Option<String>,
    Vec<crate::db::MediaStreamRecord>,
) {
    if let Some(pm) = probe {
        match pm.probe_file(video_path).await {
            Ok(res) if !res.streams.is_empty() => {
                let chapters_json =
                    serde_json::to_string(&res.chapters).unwrap_or_else(|_| "[]".to_string());
                return (
                    "probed".to_string(),
                    res.duration_ms,
                    res.bitrate,
                    res.video_codec,
                    res.audio_codec,
                    res.width,
                    res.height,
                    chapters_json,
                    Some(now_iso()),
                    res.streams,
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(file = %video_path.display(), error = %e, "ffprobe 探测失败，降级为轻量解析");
            }
        }
    }

    let streams = parser::build_light_streams(
        container, hint_w, hint_h, hint_vc, hint_vr, hint_bd, hint_ac, hint_ch,
    );
    (
        "light".to_string(),
        None,
        None,
        hint_vc.map(|s| s.to_string()),
        hint_ac.map(|s| s.to_string()),
        hint_w,
        hint_h,
        "[]".to_string(),
        None,
        streams,
    )
}

#[cfg(all(test, unix))]
mod symlink_scan_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn partial_scan_maps_canonical_symlink_back_to_library_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let real_movies = tmp.path().join("CACHEDEV1_DATA").join("Movies");
        let film_dir = real_movies.join("Blade.Runner.2017");
        fs::create_dir_all(&film_dir).unwrap();
        let real_file = film_dir.join("Blade.Runner.2049.2017.mkv");
        fs::write(&real_file, b"FAKE_MOVIE_BYTES").unwrap();

        let share_movies = tmp.path().join("share_Movies");
        symlink(&real_movies, &share_movies).unwrap();

        let paths = AppPaths::from_data_dir(&data_dir);
        paths.ensure_dirs().unwrap();
        let db = Database::open(&paths.db_path).unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.plex_metadata_enabled = false;
        settings.enable_public_fallback = false;
        settings.enable_ffprobe = false;
        settings.auto_empty_trash = false;
        db.save_settings(&settings).unwrap();

        let lib = db
            .create_library(
                "电影",
                "movies",
                &[share_movies.to_string_lossy().to_string()],
                false,
            )
            .unwrap();

        // 1. 全库扫描按配置软链前缀入库
        let job1 = scan_library_with_probe(&db, &paths, &lib.id, None, None)
            .await
            .unwrap();
        assert_eq!(job1.status, "completed");
        let states1 = db.list_library_file_scan_states(&lib.id).unwrap();
        assert_eq!(states1.len(), 1);
        let expected_path = share_movies
            .join("Blade.Runner.2017")
            .join("Blade.Runner.2049.2017.mkv")
            .to_string_lossy()
            .to_string();
        assert!(states1.contains_key(&expected_path));

        // 2. 模拟 Watcher 传入 canonicalize 后的真实物理目录路径执行局部扫描：不得重复入库
        let job2 = scan_library_dirs_with_probe(
            &db,
            &paths,
            &lib.id,
            std::slice::from_ref(&film_dir),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(job2.status, "completed");
        let states2 = db.list_library_file_scan_states(&lib.id).unwrap();
        assert_eq!(states2.len(), 1, "软链局部扫描不得产生重复 media_files");
        assert!(states2.contains_key(&expected_path));

        // 3. 删除物理文件后再次以规范路径触发局部扫描：须正确识别并移入回收站
        fs::remove_file(&real_file).unwrap();
        let job3 = scan_library_dirs_with_probe(&db, &paths, &lib.id, &[film_dir], None, None)
            .await
            .unwrap();
        assert_eq!(job3.status, "completed");
        let trashed_cnt = db.count_trashed_items(Some(&lib.id)).unwrap();
        assert_eq!(trashed_cnt, 1, "软链目录下删除文件后局部扫描须正确标为回收站");
    }
}

