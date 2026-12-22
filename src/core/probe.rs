use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::db::{ChapterEntry, MediaStreamRecord};

/// 仅管理可选的 `ffprobe` 媒体探测工具（纯 Direct Play 架构，不包含视频转码）。
#[derive(Debug, Clone)]
pub struct MediaTools {
    pub ffprobe_path: Option<PathBuf>,
}

impl MediaTools {
    pub fn discover() -> Self {
        let ffprobe_path = discover_binary("QNAP_INFUSE_FFPROBE", "ffprobe");
        if let Some(p) = &ffprobe_path {
            tracing::info!(path = %p.display(), "检测到 ffprobe，将启用精确媒体轨道探测");
        } else {
            tracing::info!("未检测到 ffprobe，将平滑降级为轻量文件名/NFO 探测模式");
        }
        Self { ffprobe_path }
    }

    pub fn new(ffprobe_path: Option<PathBuf>) -> Self {
        Self { ffprobe_path }
    }

    pub fn none() -> Self {
        Self { ffprobe_path: None }
    }

    pub fn has_ffprobe(&self) -> bool {
        self.ffprobe_path.is_some()
    }
}

fn discover_binary(env_var: &str, name: &str) -> Option<PathBuf> {
    if let Ok(val) = std::env::var(env_var) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("bin").join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub duration_ms: Option<i64>,
    pub bitrate: Option<i64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub streams: Vec<MediaStreamRecord>,
    pub chapters: Vec<ChapterEntry>,
}

/// 单并发 `ffprobe` 探测管理器（`Semaphore::new(1)` 保护 ARM64 NAS CPU 与磁盘 I/O）。
#[derive(Clone)]
pub struct ProbeManager {
    tools: MediaTools,
    sem: Arc<Semaphore>,
}

impl ProbeManager {
    pub fn discover() -> Self {
        Self::new(MediaTools::discover())
    }

    pub fn new(tools: MediaTools) -> Self {
        Self {
            tools,
            sem: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn has_ffprobe(&self) -> bool {
        self.tools.has_ffprobe()
    }

    pub fn ffprobe_path(&self) -> Option<&Path> {
        self.tools.ffprobe_path.as_deref()
    }

    pub async fn probe_file(&self, path: &Path) -> Result<ProbeResult, String> {
        let Some(ffprobe) = &self.tools.ffprobe_path else {
            return Err("未检测到 ffprobe 二进制".to_string());
        };
        if !path.is_file() {
            return Err("媒体文件不存在".to_string());
        }

        let _permit = self
            .sem
            .acquire()
            .await
            .map_err(|_| "获取探测队列信号量失败".to_string())?;

        let fut = Command::new(ffprobe)
            .arg("-v")
            .arg("quiet")
            .arg("-print_format")
            .arg("json")
            .arg("-show_format")
            .arg("-show_streams")
            .arg("-show_chapters")
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();

        let output = tokio::time::timeout(Duration::from_secs(30), fut)
            .await
            .map_err(|_| "ffprobe 探测超时 (30s)".to_string())?
            .map_err(|e| format!("执行 ffprobe 失败: {e}"))?;

        if !output.status.success() {
            return Err(format!("ffprobe 返回非零状态: {}", output.status));
        }

        let raw: FfprobeOutput = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("解析 ffprobe JSON 失败: {e}"))?;

        Ok(convert_ffprobe_output(raw))
    }
}

fn convert_ffprobe_output(raw: FfprobeOutput) -> ProbeResult {
    let duration_ms = raw
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|s| s.parse::<f64>().ok())
        .map(|sec| (sec * 1000.0).round() as i64);

    let bitrate = raw
        .format
        .as_ref()
        .and_then(|f| f.bit_rate.as_deref())
        .and_then(|s| s.parse::<i64>().ok());

    let mut video_codec: Option<String> = None;
    let mut audio_codec: Option<String> = None;
    let mut width: Option<i32> = None;
    let mut height: Option<i32> = None;
    let mut streams: Vec<MediaStreamRecord> = Vec::new();

    for st in raw.streams {
        let stype = match st.codec_type.as_deref() {
            Some("video") => {
                // 跳过 attached_pic（内嵌封面图）
                if st
                    .disposition
                    .as_ref()
                    .and_then(|d| d.attached_pic)
                    .unwrap_or(0)
                    != 0
                {
                    continue;
                }
                "Video"
            }
            Some("audio") => "Audio",
            Some("subtitle") => "Subtitle",
            _ => continue,
        };

        let is_default = st
            .disposition
            .as_ref()
            .and_then(|d| d.default)
            .unwrap_or(0)
            != 0;
        let is_forced = st
            .disposition
            .as_ref()
            .and_then(|d| d.forced)
            .unwrap_or(0)
            != 0;

        let language = st
            .tags
            .as_ref()
            .and_then(|t| t.language.clone())
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("und"));
        let title = st
            .tags
            .as_ref()
            .and_then(|t| t.title.clone())
            .filter(|s| !s.trim().is_empty());

        let (bit_depth, video_range) = if stype == "Video" {
            let bd = st
                .bits_per_raw_sample
                .as_deref()
                .and_then(|s| s.parse::<i32>().ok())
                .or_else(|| infer_bit_depth_from_pix_fmt(st.pix_fmt.as_deref()));
            let vr = detect_video_range(&st);
            if video_codec.is_none() {
                video_codec = st.codec_name.clone();
                width = st.width;
                height = st.height;
            }
            (bd, Some(vr))
        } else {
            if stype == "Audio" && audio_codec.is_none() {
                audio_codec = st.codec_name.clone();
            }
            (None, None)
        };

        streams.push(MediaStreamRecord {
            stream_index: st.index.unwrap_or(streams.len() as i32),
            stream_type: stype.to_string(),
            codec: st.codec_name,
            language,
            title,
            width: if stype == "Video" { st.width } else { None },
            height: if stype == "Video" { st.height } else { None },
            bit_depth,
            video_range,
            channels: if stype == "Audio" { st.channels } else { None },
            is_default,
            is_forced,
            is_external: false,
            profile: st.profile,
            color_transfer: st.color_transfer,
            color_primaries: st.color_primaries,
            channel_layout: st.channel_layout,
            codec_long_name: st.codec_long_name,
        });
    }

    let chapters = raw
        .chapters
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let start_ms = c
                .start_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v * 1000.0).round() as i64)
                .unwrap_or(0);
            let end_ms = c
                .end_time
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v * 1000.0).round() as i64)
                .unwrap_or(start_ms);
            let title = c
                .tags
                .and_then(|t| t.title)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Chapter {}", i + 1));
            ChapterEntry {
                index: i as i32,
                title,
                start_ms,
                end_ms,
            }
        })
        .collect();

    ProbeResult {
        duration_ms,
        bitrate,
        video_codec,
        audio_codec,
        width,
        height,
        streams,
        chapters,
    }
}

fn infer_bit_depth_from_pix_fmt(pix_fmt: Option<&str>) -> Option<i32> {
    let pf = pix_fmt?.to_ascii_lowercase();
    if pf.contains("12le") || pf.contains("12be") || pf.contains("p12") {
        Some(12)
    } else if pf.contains("10le") || pf.contains("10be") || pf.contains("p10") || pf.contains("p010") {
        Some(10)
    } else if pf.contains("yuv420p") || pf.contains("yuv422p") || pf.contains("yuv444p") || pf.contains("nv12") {
        Some(8)
    } else {
        None
    }
}

fn detect_video_range(st: &FfprobeStream) -> String {
    let has_dovi = st.side_data_list.iter().any(|sd| {
        sd.side_data_type
            .as_deref()
            .map(|t| t.to_ascii_lowercase().contains("dovi"))
            .unwrap_or(false)
    });
    if has_dovi {
        return "DOVI".to_string();
    }
    let has_hdr10_plus = st.side_data_list.iter().any(|sd| {
        sd.side_data_type
            .as_deref()
            .map(|t| {
                let l = t.to_ascii_lowercase();
                l.contains("dynamic hdr") || l.contains("hdr10+")
            })
            .unwrap_or(false)
    });
    if has_hdr10_plus {
        return "HDR10+".to_string();
    }
    match st.color_transfer.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("smpte2084") => "HDR10".to_string(),
        Some("arib-std-b67") => "HLG".to_string(),
        _ => "SDR".to_string(),
    }
}

/// 纯 Rust 将 `.srt` 字幕内容转换为 WebVTT（零外部进程依赖）。
pub fn srt_to_webvtt(srt: &str) -> String {
    let normalized = srt
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut out = String::with_capacity(normalized.len() + 16);
    out.push_str("WEBVTT\n\n");

    for line in normalized.lines() {
        if line.contains("-->") {
            let converted = line
                .split("-->")
                .map(|part| part.trim().replace(',', "."))
                .collect::<Vec<_>>()
                .join(" --> ");
            out.push_str(&converted);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }

    out
}

#[derive(Deserialize, Default)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    #[serde(default)]
    chapters: Vec<FfprobeChapter>,
}

#[derive(Deserialize, Default)]
struct FfprobeFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
}

#[derive(Deserialize, Default)]
struct FfprobeStream {
    index: Option<i32>,
    codec_name: Option<String>,
    codec_long_name: Option<String>,
    codec_type: Option<String>,
    profile: Option<String>,
    width: Option<i32>,
    height: Option<i32>,
    pix_fmt: Option<String>,
    bits_per_raw_sample: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    channels: Option<i32>,
    channel_layout: Option<String>,
    disposition: Option<FfprobeDisposition>,
    tags: Option<FfprobeTags>,
    #[serde(default)]
    side_data_list: Vec<FfprobeSideData>,
}

#[derive(Deserialize, Default)]
struct FfprobeDisposition {
    default: Option<i32>,
    forced: Option<i32>,
    attached_pic: Option<i32>,
}

#[derive(Deserialize, Default)]
struct FfprobeTags {
    language: Option<String>,
    title: Option<String>,
}

#[derive(Deserialize, Default)]
struct FfprobeSideData {
    side_data_type: Option<String>,
}

#[derive(Deserialize, Default)]
struct FfprobeChapter {
    start_time: Option<String>,
    end_time: Option<String>,
    tags: Option<FfprobeTags>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srt_to_webvtt() {
        let srt = "\u{feff}1\r\n00:00:01,250 --> 00:00:04,500\r\n你好，世界！\r\n";
        let vtt = srt_to_webvtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.250 --> 00:00:04.500"));
        assert!(vtt.contains("你好，世界！"));
        assert!(!vtt.contains("00:00:01,250"));
    }

    #[test]
    fn detects_hdr_and_dovi() {
        let mut st = FfprobeStream {
            color_transfer: Some("smpte2084".into()),
            ..Default::default()
        };
        assert_eq!(detect_video_range(&st), "HDR10");
        st.color_transfer = Some("arib-std-b67".into());
        assert_eq!(detect_video_range(&st), "HLG");
        st.side_data_list.push(FfprobeSideData {
            side_data_type: Some("DOVI configuration record".into()),
        });
        assert_eq!(detect_video_range(&st), "DOVI");
    }

    #[test]
    fn none_tools_graceful() {
        let mgr = ProbeManager::new(MediaTools::none());
        assert!(!mgr.has_ffprobe());
    }
}
