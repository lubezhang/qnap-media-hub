use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

type LogLevelReloadFn = Box<dyn Fn(bool, bool) + Send + Sync>;
static LOG_LEVEL_RELOADER: OnceLock<LogLevelReloadFn> = OnceLock::new();

/// 注册运行时日志级别热更新回调（由 `main.rs` 绑定至 `tracing_subscriber::reload::Handle`）。
pub fn register_log_level_reloader<F>(f: F)
where
    F: Fn(bool, bool) + Send + Sync + 'static,
{
    let _ = LOG_LEVEL_RELOADER.set(Box::new(f));
}

/// 根据设置中的 `log_debug` / `log_verbose` 实时切换 tracing 日志级别。
pub fn apply_dynamic_log_level(debug: bool, verbose: bool) {
    if let Some(cb) = LOG_LEVEL_RELOADER.get() {
        cb(debug, verbose);
    }
}

use serde::Serialize;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

use crate::db::now_iso;

const MAX_LOG_ENTRIES: usize = 1000;
const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub id: u64,
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

#[derive(Clone)]
pub struct LogBuffer {
    inner: Arc<LogBufferInner>,
}

enum LogDiskMsg {
    Line(String),
    Flush(mpsc::SyncSender<()>),
}

struct LogBufferInner {
    next_id: AtomicU64,
    entries: Mutex<VecDeque<LogEntry>>,
    tx: broadcast::Sender<LogEntry>,
    disk_tx: Option<mpsc::SyncSender<LogDiskMsg>>,
    max_files: Arc<AtomicU64>,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new(None, 5)
    }
}

impl LogBuffer {
    pub fn new(log_file: Option<PathBuf>, max_files: u32) -> Self {
        let max_files_arc = Arc::new(AtomicU64::new(max_files.clamp(1, 20) as u64));
        let disk_tx = log_file.map(|path| {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let (tx, rx) = mpsc::sync_channel::<LogDiskMsg>(2048);
            let keep_arc = max_files_arc.clone();
            let _ = std::thread::Builder::new()
                .name("log-writer".to_string())
                .spawn(move || {
                    let mut writer: Option<BufWriter<File>> = None;
                    let mut cur_len: u64 = 0;
                    let mut pending_lines: usize = 0;
                    loop {
                        match rx.recv_timeout(Duration::from_secs(1)) {
                            Ok(LogDiskMsg::Line(line)) => {
                                if cur_len >= MAX_LOG_FILE_BYTES && writer.is_some() {
                                    if let Some(mut w) = writer.take() {
                                        let _ = w.flush();
                                    }
                                    let keep = keep_arc.load(Ordering::Relaxed) as usize;
                                    rotate_file(&path, keep);
                                    cur_len = 0;
                                    pending_lines = 0;
                                }
                                if writer.is_none() {
                                    if let Ok(f) =
                                        OpenOptions::new().create(true).append(true).open(&path)
                                    {
                                        cur_len = f.metadata().map(|m| m.len()).unwrap_or(0);
                                        if cur_len >= MAX_LOG_FILE_BYTES {
                                            drop(f);
                                            let keep = keep_arc.load(Ordering::Relaxed) as usize;
                                            rotate_file(&path, keep);
                                            if let Ok(f2) = OpenOptions::new()
                                                .create(true)
                                                .append(true)
                                                .open(&path)
                                            {
                                                cur_len = 0;
                                                writer = Some(BufWriter::with_capacity(16 * 1024, f2));
                                            }
                                        } else {
                                            writer = Some(BufWriter::with_capacity(16 * 1024, f));
                                        }
                                    }
                                }
                                if let Some(ref mut w) = writer {
                                    let bytes = line.as_bytes();
                                    if w.write_all(bytes).is_ok() {
                                        cur_len = cur_len.saturating_add(bytes.len() as u64);
                                        pending_lines += 1;
                                        if pending_lines >= 32 {
                                            let _ = w.flush();
                                            pending_lines = 0;
                                        }
                                    } else {
                                        writer = None;
                                        pending_lines = 0;
                                    }
                                }
                            }
                            Ok(LogDiskMsg::Flush(ack)) => {
                                if let Some(ref mut w) = writer {
                                    let _ = w.flush();
                                }
                                pending_lines = 0;
                                let _ = ack.try_send(());
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if pending_lines > 0 {
                                    if let Some(ref mut w) = writer {
                                        let _ = w.flush();
                                    }
                                    pending_lines = 0;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                if let Some(mut w) = writer.take() {
                                    let _ = w.flush();
                                }
                                break;
                            }
                        }
                    }
                });
            tx
        });
        let (tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(LogBufferInner {
                next_id: AtomicU64::new(1),
                entries: Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
                tx,
                disk_tx,
                max_files: max_files_arc,
            }),
        }
    }

    pub fn set_max_files(&self, max_files: u32) {
        self.inner
            .max_files
            .store(max_files.clamp(1, 20) as u64, Ordering::Relaxed);
    }

    pub fn push(&self, level: &str, target: &str, message: String) {
        let sanitized = redact_secrets(&message);
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = LogEntry {
            id,
            timestamp: now_iso(),
            level: level.to_ascii_uppercase(),
            target: target.to_string(),
            message: sanitized,
        };
        if let Ok(mut guard) = self.inner.entries.lock() {
            if guard.len() >= MAX_LOG_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }
        let _ = self.inner.tx.send(entry.clone());
        self.write_to_disk(&entry);
    }

    fn write_to_disk(&self, entry: &LogEntry) {
        let Some(ref tx) = self.inner.disk_tx else {
            return;
        };
        let line = format!(
            "{} [{}] {} - {}\n",
            entry.timestamp, entry.level, entry.target, entry.message
        );
        // 有界非阻塞投递，高负载下宁可丢日志也绝不阻塞 Tokio 工作线程
        let _ = tx.try_send(LogDiskMsg::Line(line));
    }

    pub fn flush(&self) {
        let Some(ref tx) = self.inner.disk_tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let mut msg = LogDiskMsg::Flush(ack_tx);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let enqueued = loop {
            match tx.try_send(msg) {
                Ok(()) => break true,
                Err(mpsc::TrySendError::Full(returned)) => {
                    if std::time::Instant::now() >= deadline {
                        break false;
                    }
                    msg = returned;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => break false,
            }
        };
        if enqueued {
            let _ = ack_rx.recv_timeout(Duration::from_secs(3));
        }
    }

    pub fn recent(&self, level: Option<&str>, q: Option<&str>, limit: usize) -> Vec<LogEntry> {
        let level_rank = level.map(crate::core::dict::log_level_rank).unwrap_or(0);
        let q_lower = q
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let guard = match self.inner.entries.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let cap = limit.clamp(1, MAX_LOG_ENTRIES);
        let filtered: Vec<LogEntry> = guard
            .iter()
            .filter(|e| {
                if rank_of(&e.level) < level_rank {
                    return false;
                }
                if let Some(ref ql) = q_lower {
                    return e.message.to_ascii_lowercase().contains(ql)
                        || e.target.to_ascii_lowercase().contains(ql);
                }
                true
            })
            .cloned()
            .collect();
        let skip = filtered.len().saturating_sub(cap);
        filtered.into_iter().skip(skip).collect()
    }

    pub fn export_text(&self) -> String {
        let entries = self.recent(None, None, MAX_LOG_ENTRIES);
        let mut out = String::new();
        for e in entries {
            out.push_str(&format!(
                "{} [{}] {} - {}\n",
                e.timestamp, e.level, e.target, e.message
            ));
        }
        out
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.inner.tx.subscribe()
    }

    pub fn layer(&self) -> LogCaptureLayer {
        LogCaptureLayer {
            buffer: self.clone(),
        }
    }
}

fn rank_of(level: &str) -> u8 {
    crate::core::dict::log_level_rank(level)
}

fn rotate_file(path: &PathBuf, keep: usize) {
    let keep = keep.max(1);
    for idx in (1..keep).rev() {
        let from = path.with_extension(format!("log.{idx}"));
        let to = path.with_extension(format!("log.{}", idx + 1));
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    let first = path.with_extension("log.1");
    let _ = fs::rename(path, first);
}

pub fn redact_secrets(msg: &str) -> String {
    let mut out = msg.to_string();
    let keys = [
        "password=",
        "pw=",
        "pairing_code=",
        "token=",
        "x-plex-token=",
        "x-emby-token=",
        "x-mediabrowser-token=",
        "api_key=",
        "apikey=",
        "plex_metadata_token=",
        "tmdb_api_key=",
        "opensubtitles_api_key=",
        "assrt_token=",
        "api-key=",
        "token=\"",
        "authorization: ",
        "bearer ",
    ];
    for key in keys {
        let mut search_from = 0usize;
        while search_from < out.len() {
            let lower_slice = out[search_from..].to_ascii_lowercase();
            let Some(rel_pos) = lower_slice.find(key) else {
                break;
            };
            let start = search_from + rel_pos + key.len();
            if start >= out.len() {
                break;
            }
            let rest = &out[start..];
            let end_offset = rest
                .find(['&', ' ', '"', '\'', ',', '}', '\n', '\r'])
                .unwrap_or(rest.len());
            if end_offset > 0 && &rest[..end_offset] != "***" {
                out.replace_range(start..start + end_offset, "***");
                search_from = start + 3;
            } else {
                search_from = start + end_offset.max(1);
            }
        }
    }
    out
}

pub struct LogCaptureLayer {
    buffer: LogBuffer,
}

struct MessageVisitor {
    message: String,
    fields: Vec<String>,
}

impl MessageVisitor {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: Vec::new(),
        }
    }

    fn finish(self) -> String {
        if self.fields.is_empty() {
            self.message
        } else if self.message.is_empty() {
            self.fields.join(" ")
        } else {
            format!("{} ({})", self.message, self.fields.join(", "))
        }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }
}

impl<S: Subscriber> Layer<S> for LogCaptureLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = MessageVisitor::new();
        event.record(&mut visitor);
        self.buffer
            .push(meta.level().as_str(), meta.target(), visitor.finish());
    }
}
