use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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

struct LogBufferInner {
    next_id: AtomicU64,
    entries: Mutex<VecDeque<LogEntry>>,
    tx: broadcast::Sender<LogEntry>,
    log_file: Mutex<Option<PathBuf>>,
    max_files: AtomicU64,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new(None, 5)
    }
}

impl LogBuffer {
    pub fn new(log_file: Option<PathBuf>, max_files: u32) -> Self {
        if let Some(ref p) = log_file {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let (tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(LogBufferInner {
                next_id: AtomicU64::new(1),
                entries: Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
                tx,
                log_file: Mutex::new(log_file),
                max_files: AtomicU64::new(max_files.clamp(1, 20) as u64),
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
        let path_opt = self.inner.log_file.lock().ok().and_then(|g| g.clone());
        let Some(path) = path_opt else {
            return;
        };
        let line = format!(
            "{} [{}] {} - {}\n",
            entry.timestamp, entry.level, entry.target, entry.message
        );
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() >= MAX_LOG_FILE_BYTES {
                let keep = self.inner.max_files.load(Ordering::Relaxed) as usize;
                rotate_file(&path, keep);
            }
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn recent(&self, level: Option<&str>, q: Option<&str>, limit: usize) -> Vec<LogEntry> {
        let level_rank = match level.map(|s| s.to_ascii_uppercase()).as_deref() {
            Some("ERROR") => 4,
            Some("WARN") => 3,
            Some("INFO") => 2,
            Some("DEBUG") => 1,
            Some("TRACE") => 0,
            _ => 0,
        };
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
    match level {
        "ERROR" => 4,
        "WARN" => 3,
        "INFO" => 2,
        "DEBUG" => 1,
        _ => 0,
    }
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

fn redact_secrets(msg: &str) -> String {
    let mut out = msg.to_string();
    for key in [
        "password=",
        "pw=",
        "token=",
        "X-Plex-Token=",
        "X-Emby-Token=",
        "api_key=",
        "plex_metadata_token=",
    ] {
        if let Some(pos) = out.to_ascii_lowercase().find(&key.to_ascii_lowercase()) {
            let start = pos + key.len();
            let rest = &out[start..];
            let end_offset = rest
                .find(|c: char| c == '&' || c == ' ' || c == '"' || c == '\'' || c == ',' || c == '}')
                .unwrap_or(rest.len());
            if end_offset > 0 && &rest[..end_offset] != "***" {
                out.replace_range(start..start + end_offset, "***");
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
