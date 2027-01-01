use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::dict::normalize_subtitle_lang;
use crate::core::events::{EventBus, ServerEvent};
use crate::core::subtitle_pack::{
    extract_zip_entry_bytes_from_mem, match_pack_entries_to_targets, parse_zip_entries_from_bytes,
    save_and_attach_subtitle,
};
use crate::core::subtitles::{
    build_search_context, download_cached_subtitle, lang_matches_target, search_assrt_season_pack,
    search_subtitles_with_ctx, SubtitleSearchCache, SubtitleSearchRequest,
};
use crate::db::{now_iso, Database, ExternalSubtitleRecord, MediaItemRecord, MediaStreamRecord};

const MAX_JOB_HISTORY: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSubtitleOptions {
    #[serde(default = "default_zh_cn")]
    pub language: String,
    #[serde(default = "default_true")]
    pub skip_existing_zh: bool,
    #[serde(default = "default_true")]
    pub prefer_ass: bool,
    #[serde(default = "default_true")]
    pub set_default: bool,
    #[serde(default = "default_true")]
    pub enable_pack_search: bool,
    #[serde(default)]
    pub overwrite_existing: bool,
    #[serde(default = "default_trigger_manual")]
    pub trigger_source: String,
}

fn default_zh_cn() -> String {
    "zh-CN".to_string()
}

fn default_true() -> bool {
    true
}

fn default_trigger_manual() -> String {
    "manual".to_string()
}

impl Default for BatchSubtitleOptions {
    fn default() -> Self {
        Self {
            language: default_zh_cn(),
            skip_existing_zh: true,
            prefer_ass: true,
            set_default: true,
            enable_pack_search: true,
            overwrite_existing: false,
            trigger_source: default_trigger_manual(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleTargetFile {
    pub item_id: String,
    pub file_id: String,
    pub series_id: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub title: String,
    pub video_path: String,
    pub video_filename: String,
    pub has_embedded_zh: bool,
    pub has_external_zh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeSubtitleOutcome {
    pub item_id: String,
    pub file_id: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub title: String,
    pub status: String, // "downloaded" | "skipped" | "not_found" | "failed" | "cancelled"
    pub provider: Option<String>,
    pub subtitle_title: Option<String>,
    pub format: Option<String>,
    pub language: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleBatchJobSnapshot {
    pub job_id: String,
    pub target_item_id: String,
    pub target_title: String,
    pub target_type: String,
    pub library_id: String,
    pub trigger_source: String,
    pub status: String, // "running" | "completed" | "failed" | "cancelled"
    pub total: usize,
    pub processed: usize,
    pub downloaded: usize,
    pub skipped: usize,
    pub not_found: usize,
    pub failed: usize,
    pub current_item: Option<String>,
    pub detail: Option<String>,
    pub provider_notes: Vec<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub items: Vec<EpisodeSubtitleOutcome>,
}

fn is_zh_marker(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let norm = normalize_subtitle_lang(s);
    if matches!(norm.as_str(), "zh-CN" | "zh-TW") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if s.contains('中') || s.contains('简') || s.contains('簡') || s.contains('繁') || s.contains('體') {
        return true;
    }
    lower
        .split(['.', '-', '_', ' ', '(', ')', '[', ']', '/'])
        .any(|tok| matches!(tok, "zh" | "zho" | "chi" | "chs" | "cht" | "cn" | "sc" | "tc" | "gb" | "big5" | "jpsc" | "jptc" | "hans" | "hant"))
}

/// 检查媒体文件是否已存在内封中文字幕轨或外挂中文字幕。
pub fn has_chinese_subtitle(
    streams: &[MediaStreamRecord],
    subs: &[ExternalSubtitleRecord],
) -> (bool, bool) {
    let has_emb = streams.iter().any(|s| {
        s.stream_type.eq_ignore_ascii_case("Subtitle")
            && (s.language.as_deref().map(is_zh_marker).unwrap_or(false)
                || s.title.as_deref().map(is_zh_marker).unwrap_or(false))
    });
    let has_ext = subs.iter().any(|s| {
        s.language.as_deref().map(is_zh_marker).unwrap_or(false)
            || s.title.as_deref().map(is_zh_marker).unwrap_or(false)
            || Path::new(&s.path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(is_zh_marker)
                .unwrap_or(false)
    });
    (has_emb, has_ext)
}

/// 收集电影、单集、单季或整部剧集下的全部待处理视频文件，并批量加载中文字幕覆盖状态。
pub fn collect_targets_for_item(
    db: &Database,
    item_id: &str,
) -> Result<(MediaItemRecord, Vec<SubtitleTargetFile>), String> {
    let item = db
        .get_media_item(item_id)?
        .ok_or_else(|| "媒体条目不存在".to_string())?;

    let ep_files: Vec<(MediaItemRecord, Vec<crate::db::MediaFileRecord>)> =
        match item.item_type.as_str() {
            "Series" => db.list_series_episode_files(&item.id)?,
            "Season" => {
                let series_id = item
                    .series_id
                    .as_deref()
                    .or(item.parent_id.as_deref())
                    .unwrap_or(&item.id);
                let all = db.list_series_episode_files(series_id)?;
                all.into_iter()
                    .filter(|(ep, _)| {
                        ep.parent_id.as_deref() == Some(item.id.as_str())
                            || (item.season_number.is_some()
                                && ep.season_number == item.season_number)
                    })
                    .collect()
            }
            _ => {
                let files = db.list_media_files_for_item(&item.id)?;
                vec![(item.clone(), files)]
            }
        };

    let all_file_ids: Vec<String> = ep_files
        .iter()
        .flat_map(|(_, fs)| fs.iter().map(|f| f.id.clone()))
        .collect();
    let id_refs: Vec<&str> = all_file_ids.iter().map(String::as_str).collect();
    let streams_map = db.batch_list_streams(&id_refs).unwrap_or_default();
    let subs_map = db.batch_list_subtitles(&id_refs).unwrap_or_default();

    let mut targets = Vec::new();
    for (ep, files) in ep_files {
        for f in files {
            let st = streams_map.get(&f.id).map(Vec::as_slice).unwrap_or(&[]);
            let sb = subs_map.get(&f.id).map(Vec::as_slice).unwrap_or(&[]);
            let (has_embedded_zh, has_external_zh) = has_chinese_subtitle(st, sb);
            let video_filename = Path::new(&f.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&f.path)
                .to_string();
            targets.push(SubtitleTargetFile {
                item_id: ep.id.clone(),
                file_id: f.id,
                series_id: ep.series_id.clone(),
                season_number: ep.season_number,
                episode_number: ep.episode_number,
                title: ep.title.clone(),
                video_path: f.path,
                video_filename,
                has_embedded_zh,
                has_external_zh,
            });
        }
    }

    Ok((item, targets))
}

#[derive(Clone)]
struct JobEntry {
    snapshot: SubtitleBatchJobSnapshot,
    cancelled: Arc<AtomicBool>,
    control: Arc<crate::core::events::JobControl>,
}

#[derive(Clone, Default)]
pub struct SubtitleBatchManager {
    inner: Arc<Mutex<Vec<JobEntry>>>,
}

impl SubtitleBatchManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_job(&self, job_id: &str) -> Option<SubtitleBatchJobSnapshot> {
        let map = self.inner.lock().ok()?;
        map.iter()
            .find(|e| e.snapshot.job_id == job_id)
            .map(|e| e.snapshot.clone())
    }

    pub fn find_running_for_item(&self, item_id: &str) -> Option<SubtitleBatchJobSnapshot> {
        let map = self.inner.lock().ok()?;
        map.iter()
            .find(|e| {
                e.snapshot.target_item_id == item_id
                    && matches!(e.snapshot.status.as_str(), "running" | "paused")
            })
            .map(|e| e.snapshot.clone())
    }

    pub fn cancel_job(&self, job_id: &str) -> Option<SubtitleBatchJobSnapshot> {
        let mut map = self.inner.lock().ok()?;
        let entry = map.iter_mut().find(|e| e.snapshot.job_id == job_id)?;
        entry.cancelled.store(true, Ordering::SeqCst);
        entry.control.stop();
        if matches!(entry.snapshot.status.as_str(), "running" | "paused") {
            entry.snapshot.detail = Some("正在取消任务…".to_string());
        }
        Some(entry.snapshot.clone())
    }

    fn update_job<F: FnOnce(&mut SubtitleBatchJobSnapshot)>(&self, job_id: &str, f: F) {
        if let Ok(mut list) = self.inner.lock() {
            if let Some(entry) = list.iter_mut().find(|e| e.snapshot.job_id == job_id) {
                f(&mut entry.snapshot);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_batch_job(
        &self,
        db: Database,
        events: EventBus,
        sub_cache: SubtitleSearchCache,
        roots: Vec<PathBuf>,
        user_id: String,
        target_item_id: String,
        options: BatchSubtitleOptions,
    ) -> Result<SubtitleBatchJobSnapshot, String> {
        if let Some(running) = self.find_running_for_item(&target_item_id) {
            return Ok(running);
        }

        let (target_item, targets) = collect_targets_for_item(&db, &target_item_id)?;
        if targets.is_empty() {
            return Err("该条目下暂无可处理的视频文件".into());
        }

        let job_id = format!("sub-{}", Uuid::new_v4().simple());
        let cancelled = Arc::new(AtomicBool::new(false));
        let ctrl_guard = events.register_job_control(&job_id);
        let control = ctrl_guard.control();
        let snapshot = SubtitleBatchJobSnapshot {
            job_id: job_id.clone(),
            target_item_id: target_item.id.clone(),
            target_title: target_item.title.clone(),
            target_type: target_item.item_type.clone(),
            library_id: target_item.library_id.clone(),
            trigger_source: options.trigger_source.clone(),
            status: "running".to_string(),
            total: targets.len(),
            processed: 0,
            downloaded: 0,
            skipped: 0,
            not_found: 0,
            failed: 0,
            current_item: None,
            detail: Some(format!("准备处理 {} 个文件…", targets.len())),
            provider_notes: Vec::new(),
            started_at: now_iso(),
            finished_at: None,
            items: Vec::with_capacity(targets.len()),
        };

        {
            let mut list = self.inner.lock().map_err(|_| "字幕任务管理器锁异常".to_string())?;
            // 单次持锁二次复查，彻底消除并发 start_batch_job 的 TOCTOU 双任务竞态
            if let Some(existing) = list.iter().find(|e| {
                e.snapshot.target_item_id == target_item_id
                    && matches!(e.snapshot.status.as_str(), "running" | "paused")
            }) {
                return Ok(existing.snapshot.clone());
            }
            list.push(JobEntry {
                snapshot: snapshot.clone(),
                cancelled: cancelled.clone(),
                control,
            });
            while list.len() > MAX_JOB_HISTORY {
                if let Some(pos) = list
                    .iter()
                    .position(|e| !matches!(e.snapshot.status.as_str(), "running" | "paused"))
                {
                    list.remove(pos);
                } else {
                    break;
                }
            }
        }

        events.publish(ServerEvent::JobUpdate {
            job_id: job_id.clone(),
            job_type: "subtitle.batch".to_string(),
            library_id: Some(target_item.library_id.clone()),
            status: "running".to_string(),
            processed: 0,
            total: targets.len() as i64,
            detail: Some(format!("{} · 准备下载中文字幕", target_item.title)),
        });

        let mgr = self.clone();
        let ret_snap = snapshot.clone();
        let lib_id = target_item.library_id.clone();
        let t_title = target_item.title.clone();
        let t_type = target_item.item_type.clone();
        tokio::spawn(async move {
            run_batch_job(
                mgr,
                db,
                events,
                sub_cache,
                roots,
                user_id,
                job_id,
                target_item,
                targets,
                options,
                cancelled,
                ctrl_guard,
                lib_id,
                t_title,
                t_type,
            )
            .await;
        });

        Ok(ret_snap)
    }
}

fn format_ep_label(t: &SubtitleTargetFile) -> String {
    match (t.season_number, t.episode_number) {
        (Some(s), Some(e)) => format!("S{s:02}E{e:02} {}", t.title),
        _ => t.title.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_batch_job(
    mgr: SubtitleBatchManager,
    db: Database,
    events: EventBus,
    sub_cache: SubtitleSearchCache,
    roots: Vec<PathBuf>,
    user_id: String,
    job_id: String,
    target_item: MediaItemRecord,
    targets: Vec<SubtitleTargetFile>,
    options: BatchSubtitleOptions,
    cancelled: Arc<AtomicBool>,
    ctrl_guard: crate::core::events::JobControlGuard,
    library_id: String,
    target_title: String,
    target_type: String,
) {
    let settings = db.get_settings().unwrap_or_default();
    let target_lang = normalize_subtitle_lang(&options.language);
    let total = targets.len();
    let mut skip_providers: HashSet<String> = HashSet::new();
    let mut notes: Vec<String> = Vec::new();
    let mut resolved_file_ids: HashSet<String> = HashSet::new();
    let mut outcomes: Vec<EpisodeSubtitleOutcome> = Vec::new();
    let mut downloaded = 0usize;
    let mut skipped = 0usize;
    let mut not_found = 0usize;
    let mut failed = 0usize;

    let emit_progress = |mgr: &SubtitleBatchManager,
                         events: &EventBus,
                         processed: usize,
                         downloaded: usize,
                         skipped: usize,
                         not_found: usize,
                         failed: usize,
                         current: Option<String>,
                         detail: String,
                         outcomes: &[EpisodeSubtitleOutcome],
                         notes: &[String]| {
        mgr.update_job(&job_id, |s| {
            s.processed = processed;
            s.downloaded = downloaded;
            s.skipped = skipped;
            s.not_found = not_found;
            s.failed = failed;
            s.current_item = current.clone();
            s.detail = Some(detail.clone());
            s.items = outcomes.to_vec();
            s.provider_notes = notes.to_vec();
        });
        events.publish(ServerEvent::JobUpdate {
            job_id: job_id.clone(),
            job_type: "subtitle.batch".to_string(),
            library_id: Some(library_id.clone()),
            status: "running".to_string(),
            processed: processed as i64,
            total: total as i64,
            detail: Some(detail),
        });
    };

    // 1. 先跳过已有中文字幕的条目
    let mut pending: Vec<SubtitleTargetFile> = Vec::new();
    for t in &targets {
        if options.skip_existing_zh && (t.has_embedded_zh || t.has_external_zh) {
            let reason = match (t.has_embedded_zh, t.has_external_zh) {
                (true, true) => "已存在内封及外挂中文字幕",
                (true, false) => "已存在内封中文字幕",
                _ => "已存在外挂中文字幕",
            };
            skipped += 1;
            resolved_file_ids.insert(t.file_id.clone());
            outcomes.push(EpisodeSubtitleOutcome {
                item_id: t.item_id.clone(),
                file_id: t.file_id.clone(),
                season_number: t.season_number,
                episode_number: t.episode_number,
                title: t.title.clone(),
                status: "skipped".to_string(),
                provider: None,
                subtitle_title: None,
                format: None,
                language: None,
                message: Some(reason.to_string()),
            });
        } else {
            pending.push(t.clone());
        }
    }

    if !outcomes.is_empty() {
        let processed = outcomes.len();
        emit_progress(
            &mgr,
            &events,
            processed,
            downloaded,
            skipped,
            not_found,
            failed,
            None,
            format!("{target_title} · 已跳过 {skipped} 个已有中文字幕条目"),
            &outcomes,
            &notes,
        );
    }

    // 2. 整季包快速匹配（Assrt 已配置 Token 且剧集待处理 >= 2 集）
    if !cancelled.load(Ordering::SeqCst)
        && options.enable_pack_search
        && matches!(target_type.as_str(), "Series" | "Season")
        && !settings.assrt_token.trim().is_empty()
    {
        let mut by_season: BTreeMap<i32, Vec<SubtitleTargetFile>> = BTreeMap::new();
        for t in &pending {
            if let Some(sn) = t.season_number {
                if sn > 0 {
                    by_season.entry(sn).or_default().push(t.clone());
                }
            }
        }
        let series_name = if target_type == "Season" {
            build_search_context(&db, &target_item)
                .series_title
                .unwrap_or_else(|| target_item.title.clone())
        } else {
            target_item.title.clone()
        };

        for (sn, season_targets) in by_season {
            if ctrl_guard.is_stopped() {
                cancelled.store(true, Ordering::SeqCst);
            }
            if cancelled.load(Ordering::SeqCst) || skip_providers.contains("assrt") {
                break;
            }
            if ctrl_guard.is_paused() {
                mgr.update_job(&job_id, |s| {
                    s.status = "paused".to_string();
                    s.detail = Some(format!("{target_title} · 已暂停"));
                });
                events.publish(ServerEvent::JobUpdate {
                    job_id: job_id.clone(),
                    job_type: "subtitle.batch".to_string(),
                    library_id: Some(library_id.clone()),
                    status: "paused".to_string(),
                    processed: outcomes.len() as i64,
                    total: total as i64,
                    detail: Some(format!("{target_title} · 已暂停")),
                });
                if !ctrl_guard.wait_if_paused().await {
                    cancelled.store(true, Ordering::SeqCst);
                    break;
                }
                mgr.update_job(&job_id, |s| {
                    s.status = "running".to_string();
                });
            }
            if season_targets.len() < 2 {
                continue;
            }
            let pack_query = if sn == 1 {
                format!("{series_name} S01")
            } else {
                format!("{series_name} S{sn:02}")
            };
            emit_progress(
                &mgr,
                &events,
                outcomes.len(),
                downloaded,
                skipped,
                not_found,
                failed,
                Some(format!("第 {sn} 季整季包")),
                format!("{target_title} · 正在检索第 {sn} 季字幕压缩包…"),
                &outcomes,
                &notes,
            );
            match search_assrt_season_pack(&settings, &pack_query).await {
                Ok(Some((pack_name, zip_bytes))) => {
                    if let Ok(entries) = parse_zip_entries_from_bytes(&zip_bytes) {
                        let suggestions = match_pack_entries_to_targets(
                            &entries,
                            &season_targets,
                            &target_lang,
                            options.prefer_ass,
                            false,
                        );
                        let mut pack_hits = 0usize;
                        for (t, sug) in season_targets.iter().zip(suggestions) {
                            let Some(idx) = sug.matched_entry_index else {
                                continue;
                            };
                            let Ok((raw_bytes, meta)) =
                                extract_zip_entry_bytes_from_mem(&zip_bytes, idx)
                            else {
                                continue;
                            };
                            let Ok(Some(file_rec)) = db.get_media_file_by_id(&t.file_id) else {
                                continue;
                            };
                            let save_lang = if meta.language == "und" {
                                target_lang.as_str()
                            } else {
                                meta.language.as_str()
                            };
                            match save_and_attach_subtitle(
                                &db,
                                &roots,
                                Some(&user_id),
                                &file_rec,
                                &raw_bytes,
                                &meta.format,
                                save_lang,
                                &meta.filename,
                                meta.is_forced,
                                options.set_default,
                                options.overwrite_existing,
                            ) {
                                Ok(_) => {
                                    pack_hits += 1;
                                    downloaded += 1;
                                    resolved_file_ids.insert(t.file_id.clone());
                                    outcomes.push(EpisodeSubtitleOutcome {
                                        item_id: t.item_id.clone(),
                                        file_id: t.file_id.clone(),
                                        season_number: t.season_number,
                                        episode_number: t.episode_number,
                                        title: t.title.clone(),
                                        status: "downloaded".to_string(),
                                        provider: Some("assrt_pack".to_string()),
                                        subtitle_title: Some(meta.filename),
                                        format: Some(meta.format),
                                        language: Some(save_lang.to_string()),
                                        message: Some(format!("整季包匹配：{pack_name}")),
                                    });
                                }
                                Err(e) => {
                                    tracing::warn!("整季包字幕落盘失败 {}: {}", t.file_id, e);
                                }
                            }
                        }
                        if pack_hits > 0 {
                            notes.push(format!("第 {sn} 季命中伪射手整季包，批量关联 {pack_hits} 集"));
                            emit_progress(
                                &mgr,
                                &events,
                                outcomes.len(),
                                downloaded,
                                skipped,
                                not_found,
                                failed,
                                None,
                                format!("{target_title} · 第 {sn} 季整季包已关联 {pack_hits} 集"),
                                &outcomes,
                                &notes,
                            );
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                }
                Ok(None) => {}
                Err(e) => {
                    if e.contains("rate_limited") || e.contains("429") || e.contains("403") {
                        skip_providers.insert("assrt".to_string());
                        notes.push("伪射手触发限流，本轮已自动跳过该源".to_string());
                    }
                }
            }
        }
    }

    // 3. 对剩余未命中的文件逐集检索并下载
    let remaining: Vec<SubtitleTargetFile> = pending
        .into_iter()
        .filter(|t| !resolved_file_ids.contains(&t.file_id))
        .collect();

    let has_assrt = !settings.assrt_token.trim().is_empty();
    for (idx, t) in remaining.iter().enumerate() {
        if ctrl_guard.is_stopped() {
            cancelled.store(true, Ordering::SeqCst);
        } else if ctrl_guard.is_paused() {
            mgr.update_job(&job_id, |s| {
                s.status = "paused".to_string();
                s.detail = Some(format!("{target_title} · 已暂停"));
            });
            events.publish(ServerEvent::JobUpdate {
                job_id: job_id.clone(),
                job_type: "subtitle.batch".to_string(),
                library_id: Some(library_id.clone()),
                status: "paused".to_string(),
                processed: outcomes.len() as i64,
                total: total as i64,
                detail: Some(format!("{target_title} · 已暂停")),
            });
            if !ctrl_guard.wait_if_paused().await {
                cancelled.store(true, Ordering::SeqCst);
            } else {
                mgr.update_job(&job_id, |s| {
                    s.status = "running".to_string();
                });
            }
        }
        if cancelled.load(Ordering::SeqCst) {
            outcomes.push(EpisodeSubtitleOutcome {
                item_id: t.item_id.clone(),
                file_id: t.file_id.clone(),
                season_number: t.season_number,
                episode_number: t.episode_number,
                title: t.title.clone(),
                status: "cancelled".to_string(),
                provider: None,
                subtitle_title: None,
                format: None,
                language: None,
                message: Some("任务已取消".to_string()),
            });
            continue;
        }

        let ep_label = format_ep_label(t);
        emit_progress(
            &mgr,
            &events,
            outcomes.len(),
            downloaded,
            skipped,
            not_found,
            failed,
            Some(ep_label.clone()),
            format!("{target_title} · 正在搜索 {ep_label}"),
            &outcomes,
            &notes,
        );

        let (Ok(Some(item_rec)), Ok(Some(file_rec))) = (
            db.get_media_item(&t.item_id),
            db.get_media_file_by_id(&t.file_id),
        ) else {
            failed += 1;
            outcomes.push(EpisodeSubtitleOutcome {
                item_id: t.item_id.clone(),
                file_id: t.file_id.clone(),
                season_number: t.season_number,
                episode_number: t.episode_number,
                title: t.title.clone(),
                status: "failed".to_string(),
                provider: None,
                subtitle_title: None,
                format: None,
                language: None,
                message: Some("媒体记录已失效".to_string()),
            });
            continue;
        };

        let ctx = build_search_context(&db, &item_rec);
        let req = SubtitleSearchRequest {
            query: String::new(),
            language: target_lang.clone(),
            hearing_impaired: None,
            forced: None,
            prefer_ass: Some(options.prefer_ass),
        };

        match search_subtitles_with_ctx(
            &settings,
            &sub_cache,
            &item_rec,
            &file_rec,
            &ctx,
            &req,
            &skip_providers,
        )
        .await
        {
            Ok(resp) => {
                // 检查是否有字幕源触发限流/配额耗尽
                for ps in &resp.providers_status {
                    if ps.status == "rate_limited" && skip_providers.insert(ps.provider.clone()) {
                        notes.push(format!(
                            "{} 触发频率或配额限制，本轮后续剧集已自动跳过",
                            ps.label
                        ));
                    }
                }

                // 过滤防错集候选，优先精确目标语言，若目标 zh-CN 无匹配允许回退 zh-TW（反之亦然）
                let pick = resp
                    .results
                    .iter()
                    .find(|r| !r.episode_mismatch && lang_matches_target(&target_lang, &r.language))
                    .or_else(|| {
                        if target_lang == "zh-CN" {
                            resp.results
                                .iter()
                                .find(|r| !r.episode_mismatch && r.language == "zh-TW")
                        } else if target_lang == "zh-TW" {
                            resp.results
                                .iter()
                                .find(|r| !r.episode_mismatch && r.language == "zh-CN")
                        } else {
                            None
                        }
                    });

                if let Some(best) = pick {
                    match download_cached_subtitle(&settings, &sub_cache, &best.candidate_id).await {
                        Ok((bytes, ext, lang, title, is_forced)) => {
                            let save_lang = if lang == "und" {
                                target_lang.as_str()
                            } else {
                                lang.as_str()
                            };
                            match save_and_attach_subtitle(
                                &db,
                                &roots,
                                Some(&user_id),
                                &file_rec,
                                &bytes,
                                &ext,
                                save_lang,
                                &title,
                                is_forced,
                                options.set_default,
                                options.overwrite_existing,
                            ) {
                                Ok(_) => {
                                    downloaded += 1;
                                    outcomes.push(EpisodeSubtitleOutcome {
                                        item_id: t.item_id.clone(),
                                        file_id: t.file_id.clone(),
                                        season_number: t.season_number,
                                        episode_number: t.episode_number,
                                        title: t.title.clone(),
                                        status: "downloaded".to_string(),
                                        provider: Some(best.provider.clone()),
                                        subtitle_title: Some(title),
                                        format: Some(ext),
                                        language: Some(save_lang.to_string()),
                                        message: Some(if best.perfect_match {
                                            "Hash 精确匹配".to_string()
                                        } else {
                                            format!("来自 {}", best.provider_label)
                                        }),
                                    });
                                }
                                Err(e) => {
                                    failed += 1;
                                    outcomes.push(EpisodeSubtitleOutcome {
                                        item_id: t.item_id.clone(),
                                        file_id: t.file_id.clone(),
                                        season_number: t.season_number,
                                        episode_number: t.episode_number,
                                        title: t.title.clone(),
                                        status: "failed".to_string(),
                                        provider: Some(best.provider.clone()),
                                        subtitle_title: Some(best.title.clone()),
                                        format: Some(best.format.clone()),
                                        language: Some(best.language.clone()),
                                        message: Some(e),
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            if best.provider == "opensubtitles" && (e.contains("429") || e.contains("406"))
                                && skip_providers.insert("opensubtitles".to_string()) {
                                    notes.push("OpenSubtitles 每日下载配额已耗尽，本轮后续剧集已跳过".to_string());
                                }
                            failed += 1;
                            outcomes.push(EpisodeSubtitleOutcome {
                                item_id: t.item_id.clone(),
                                file_id: t.file_id.clone(),
                                season_number: t.season_number,
                                episode_number: t.episode_number,
                                title: t.title.clone(),
                                status: "failed".to_string(),
                                provider: Some(best.provider.clone()),
                                subtitle_title: Some(best.title.clone()),
                                format: Some(best.format.clone()),
                                language: Some(best.language.clone()),
                                message: Some(e),
                            });
                        }
                    }
                } else {
                    not_found += 1;
                    outcomes.push(EpisodeSubtitleOutcome {
                        item_id: t.item_id.clone(),
                        file_id: t.file_id.clone(),
                        season_number: t.season_number,
                        episode_number: t.episode_number,
                        title: t.title.clone(),
                        status: "not_found".to_string(),
                        provider: None,
                        subtitle_title: None,
                        format: None,
                        language: None,
                        message: Some("未匹配到可用中文字幕，可尝试上传 .zip 字幕包".to_string()),
                    });
                }
            }
            Err(e) => {
                failed += 1;
                outcomes.push(EpisodeSubtitleOutcome {
                    item_id: t.item_id.clone(),
                    file_id: t.file_id.clone(),
                    season_number: t.season_number,
                    episode_number: t.episode_number,
                    title: t.title.clone(),
                    status: "failed".to_string(),
                    provider: None,
                    subtitle_title: None,
                    format: None,
                    language: None,
                    message: Some(e),
                });
            }
        }

        // 节流保护，避免批量请求触发 Assrt / SubtitleCat / OpenSubtitles 限流
        if idx + 1 < remaining.len() && !cancelled.load(Ordering::SeqCst) {
            let delay_ms = if has_assrt && !skip_providers.contains("assrt") {
                3200
            } else {
                800
            };
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    let final_status = if cancelled.load(Ordering::SeqCst) {
        "cancelled"
    } else {
        "completed"
    };
    let summary = format!(
        "{target_title} · 成功 {downloaded}，跳过 {skipped}，未命中 {not_found}，失败 {failed}"
    );
    mgr.update_job(&job_id, |s| {
        s.status = final_status.to_string();
        s.processed = total;
        s.downloaded = downloaded;
        s.skipped = skipped;
        s.not_found = not_found;
        s.failed = failed;
        s.current_item = None;
        s.detail = Some(summary.clone());
        s.provider_notes = notes.clone();
        s.items = outcomes.clone();
        s.finished_at = Some(now_iso());
    });

    events.publish(ServerEvent::JobUpdate {
        job_id,
        job_type: "subtitle.batch".to_string(),
        library_id: Some(library_id.clone()),
        status: if final_status == "cancelled" {
            "stopped"
        } else {
            final_status
        }
        .to_string(),
        processed: total as i64,
        total: total as i64,
        detail: Some(summary),
    });

    if downloaded > 0 {
        events.publish(ServerEvent::MediaChanged {
            library_id: Some(library_id),
            item_id: Some(target_item.id),
            reason: "subtitle_updated".to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_chinese_embedded_and_external_subtitles() {
        let streams = vec![MediaStreamRecord {
            stream_index: 2,
            stream_type: "Subtitle".into(),
            codec: Some("ass".into()),
            language: Some("chi".into()),
            title: Some("简体中文".into()),
            width: None,
            height: None,
            bit_depth: None,
            video_range: None,
            channels: None,
            is_default: true,
            is_forced: false,
            is_external: false,
            profile: None,
            color_transfer: None,
            color_primaries: None,
            channel_layout: None,
            codec_long_name: None,
        }];
        assert_eq!(has_chinese_subtitle(&streams, &[]), (true, false));

        let subs = vec![ExternalSubtitleRecord {
            sub_index: 100,
            path: "/media/ep01.zh-CN.ass".into(),
            format: "ass".into(),
            language: Some("zh-CN".into()),
            title: None,
            is_forced: false,
            is_default: true,
            size: 1024,
            mtime_ms: 0,
        }];
        assert_eq!(has_chinese_subtitle(&[], &subs), (false, true));

        let en_subs = vec![ExternalSubtitleRecord {
            sub_index: 100,
            path: "/media/ep01.eng.srt".into(),
            format: "srt".into(),
            language: Some("eng".into()),
            title: Some("English".into()),
            is_forced: false,
            is_default: false,
            size: 1024,
            mtime_ms: 0,
        }];
        assert_eq!(has_chinese_subtitle(&[], &en_subs), (false, false));
    }
}
