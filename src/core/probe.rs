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
        let ffprobe_path = discover_binary("QNAP_MEDIA_HUB_FFPROBE", "ffprobe");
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

        const MAX_PROBE_STDOUT: u64 = 4 * 1024 * 1024;
        let mut child = Command::new(ffprobe)
            .arg("-v")
            .arg("quiet")
            .arg("-print_format")
            .arg("json")
            .arg("-show_format")
            .arg("-show_streams")
            .arg("-show_chapters")
            .arg("-i")
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("启动 ffprobe 失败: {e}"))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法读取 ffprobe stdout".to_string())?;

        let read_and_wait = async {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::new();
            let mut limited = stdout.take(MAX_PROBE_STDOUT + 1);
            limited
                .read_to_end(&mut buf)
                .await
                .map_err(|e| format!("读取 ffprobe 输出失败: {e}"))?;
            if buf.len() as u64 > MAX_PROBE_STDOUT {
                let _ = child.kill().await;
                return Err("ffprobe 输出超过 4MB 上限".to_string());
            }
            let status = child
                .wait()
                .await
                .map_err(|e| format!("等待 ffprobe 退出失败: {e}"))?;
            Ok((status, buf))
        };

        let (status, stdout_bytes) = match tokio::time::timeout(Duration::from_secs(30), read_and_wait).await {
            Ok(res) => res?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err("ffprobe 探测超时 (30s)".to_string());
            }
        };

        if !status.success() {
            return Err(format!("ffprobe 返回非零状态: {status}"));
        }

        let raw: FfprobeOutput = serde_json::from_slice(&stdout_bytes)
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

/// 解析 ASS/SSA `[Events]` 中的 `Dialogue` 字幕条，返回 `(start_vtt_time, end_vtt_time, cleaned_text)`。
fn parse_ass_dialogue_cues(ass: &str) -> Vec<(String, String, String)> {
    let normalized = ass
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut cues = Vec::new();
    let mut in_events = false;
    let mut format_cols: Vec<String> = Vec::new();

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Format:") {
            format_cols = rest
                .split(',')
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            continue;
        }
        if let Some(rest) = line.strip_prefix("Dialogue:") {
            let max_cols = if format_cols.is_empty() {
                10
            } else {
                format_cols.len()
            };
            let parts: Vec<&str> = rest.splitn(max_cols, ',').collect();
            if parts.len() < 2 {
                continue;
            }
            let start_i = format_cols.iter().position(|c| c == "start").unwrap_or(1);
            let end_i = format_cols.iter().position(|c| c == "end").unwrap_or(2);
            let text_i = format_cols
                .iter()
                .position(|c| c == "text")
                .unwrap_or(parts.len() - 1);
            let (Some(start_raw), Some(end_raw), Some(text_raw)) =
                (parts.get(start_i), parts.get(end_i), parts.get(text_i))
            else {
                continue;
            };
            let start = ass_time_to_vtt(start_raw.trim());
            let end = ass_time_to_vtt(end_raw.trim());
            if start.is_empty() || end.is_empty() {
                continue;
            }
            let cleaned = strip_ass_tags(text_raw)
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " ");
            let cleaned = cleaned.trim();
            if cleaned.is_empty() {
                continue;
            }
            cues.push((start, end, cleaned.to_string()));
        }
    }

    cues
}

/// 纯 Rust 将 `.ass`/`.ssa` 字幕内容转换为 WebVTT（剥离 `{\...}` 特效标签，零外部进程依赖）。
pub fn ass_to_webvtt(ass: &str) -> String {
    let cues = parse_ass_dialogue_cues(ass);
    let mut out = String::with_capacity(ass.len() / 2 + 32);
    out.push_str("WEBVTT\n\n");
    for (idx, (start, end, cleaned)) in cues.into_iter().enumerate() {
        out.push_str(&format!("{}\n{start} --> {end}\n{cleaned}\n\n", idx + 1));
    }
    out
}

/// 纯 Rust 将 `.ass`/`.ssa` 字幕内容转换为 SubRip (`.srt`)（剥离 `{\...}` 特效标签，零外部进程依赖）。
pub fn ass_to_srt(ass: &str) -> String {
    let cues = parse_ass_dialogue_cues(ass);
    let mut out = String::with_capacity(ass.len() / 2 + 32);
    for (idx, (start, end, cleaned)) in cues.into_iter().enumerate() {
        let start_srt = start.replace('.', ",");
        let end_srt = end.replace('.', ",");
        out.push_str(&format!(
            "{}\n{start_srt} --> {end_srt}\n{cleaned}\n\n",
            idx + 1
        ));
    }
    out
}

fn ass_time_to_vtt(t: &str) -> String {
    // ASS: H:MM:SS.cc -> VTT: HH:MM:SS.ccc
    let mut parts = t.split(':');
    let Some(h_s) = parts.next() else {
        return String::new();
    };
    let Some(m_s) = parts.next() else {
        return String::new();
    };
    let Some(sec_s) = parts.next() else {
        return String::new();
    };
    let Ok(h) = h_s.trim().parse::<u32>() else {
        return String::new();
    };
    let Ok(m) = m_s.trim().parse::<u32>() else {
        return String::new();
    };
    let (s_part, frac_part) = sec_s.split_once('.').unwrap_or((sec_s, "00"));
    let Ok(s) = s_part.trim().parse::<u32>() else {
        return String::new();
    };
    let frac_digits: String = frac_part.chars().take(3).collect();
    let ms = if frac_digits.len() == 2 {
        format!("{frac_digits}0")
    } else if frac_digits.len() == 1 {
        format!("{frac_digits}00")
    } else if frac_digits.is_empty() {
        "000".to_string()
    } else {
        frac_digits
    };
    format!("{h:02}:{m:02}:{s:02}.{ms}")
}

fn strip_ass_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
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
    fn converts_ass_to_webvtt() {
        let ass = "\u{feff}[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:02.50,0:00:05.75,Default,,0,0,0,,{\\an8\\b1}第一行\\N第二行\n";
        let vtt = ass_to_webvtt(ass);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:02.500 --> 00:00:05.750"));
        assert!(vtt.contains("第一行\n第二行"));
        assert!(!vtt.contains("\\an8"));
    }

    #[test]
    fn converts_ass_to_srt() {
        let ssa = "\u{feff}[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: Marked=0,0:00:02.50,0:00:05.75,Default,,0,0,0,,{\\an8\\pos(10,20)}惊人的强殖装甲\\N第二行\n";
        let srt = ass_to_srt(ssa);
        assert!(srt.starts_with("1\n00:00:02,500 --> 00:00:05,750\n"));
        assert!(srt.contains("惊人的强殖装甲\n第二行"));
        assert!(!srt.contains("\\an8"));
        assert!(!srt.contains("\\pos"));
        assert!(!srt.contains("00:00:02.500"));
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
