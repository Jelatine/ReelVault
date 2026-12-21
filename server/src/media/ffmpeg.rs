//! Unified async FFmpeg/FFprobe runner, capability detection, and hardware encoder runtime.

use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    process::Stdio,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};

#[derive(Debug)]
pub enum FfmpegError {
    Canceled,
    Timeout(String),
    Failed { code: i32, stderr: String },
    Io(String),
}

impl std::fmt::Display for FfmpegError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canceled => write!(f, "任务已取消"),
            Self::Timeout(msg) => write!(f, "处理超时：{msg}"),
            Self::Failed { code, stderr } => {
                let tail: String = stderr
                    .lines()
                    .rev()
                    .take(12)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n");
                write!(f, "ffmpeg 退出码 {code}: {tail}")
            }
            Self::Io(msg) => write!(f, "无法执行 ffmpeg: {msg}"),
        }
    }
}

#[derive(Clone, Default)]
pub struct JobControl {
    pub canceled: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
}

impl JobControl {
    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Default)]
pub struct FfmpegCapabilities {
    pub filters: HashSet<String>,
    pub encoders: HashSet<String>,
    pub lossless_rotate: bool,
    pub tone_mapper: String,
    pub av1_two_pass: bool,
}

impl FfmpegCapabilities {
    pub fn status_map(&self) -> BTreeMap<String, bool> {
        let has_f = |name: &str| self.filters.contains(name);
        let has_e = |name: &str| self.encoders.contains(name);
        let mut map = BTreeMap::new();
        map.insert(
            "hdr_tone_mapping".into(),
            !self.tone_mapper.is_empty() || (has_f("zscale") && has_f("tonemap")),
        );
        map.insert("deinterlace".into(), has_f("bwdif"));
        map.insert("loudness".into(), has_f("loudnorm"));
        map.insert("audio_denoise".into(), has_f("afftdn"));
        map.insert(
            "stabilize".into(),
            has_f("vidstabdetect") && has_f("vidstabtransform"),
        );
        map.insert("lut".into(), has_f("lut3d") && has_f("lut1d"));
        map.insert("denoise".into(), has_f("hqdn3d"));
        map.insert("text_watermark".into(), has_f("drawtext"));
        map.insert("transitions".into(), has_f("xfade") && has_f("acrossfade"));
        map.insert("crop_detect".into(), has_f("cropdetect"));
        map.insert("silence_detect".into(), has_f("silencedetect"));
        map.insert("gif".into(), has_f("palettegen") && has_f("paletteuse"));
        map.insert("webp".into(), has_e("libwebp_anim") || has_e("libwebp"));
        map.insert(
            "h265".into(),
            has_e("libx265") || has_e("hevc_videotoolbox") || has_e("hevc_nvenc"),
        );
        map.insert(
            "av1".into(),
            has_e("libsvtav1") || has_e("av1_nvenc") || has_e("av1_qsv") || has_e("av1_vaapi"),
        );
        map.insert("av1_two_pass".into(), self.av1_two_pass);
        map.insert("lossless_rotate".into(), self.lossless_rotate);
        map.insert("vmaf".into(), has_f("libvmaf"));
        map.insert("webm".into(), has_e("libvpx-vp9") || has_e("libvpx"));
        map.insert("mp3".into(), has_e("libmp3lame"));
        map
    }
}

#[derive(Debug, Clone)]
pub struct EncoderProbe {
    pub name: String,
    pub compiled: bool,
    pub usable: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EncoderFamily {
    pub value: &'static str,
    pub label: &'static str,
    pub supported: bool,
    pub encoders: Vec<EncoderProbe>,
}

#[derive(Clone)]
pub struct EncodingRuntime {
    pub vaapi_device: String,
    pub families: Arc<RwLock<Vec<EncoderFamily>>>,
    pub probing: Arc<AtomicBool>,
}

impl EncodingRuntime {
    pub fn new(vaapi_device: String) -> Self {
        let is_mac = cfg!(target_os = "macos");
        let is_linux = cfg!(target_os = "linux");
        let is_win = cfg!(target_os = "windows");
        let families = vec![
            EncoderFamily {
                value: "videotoolbox",
                label: "Apple VideoToolbox",
                supported: is_mac,
                encoders: vec![
                    EncoderProbe {
                        name: "h264_videotoolbox".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "hevc_videotoolbox".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                ],
            },
            EncoderFamily {
                value: "nvenc",
                label: "NVIDIA NVENC",
                supported: is_win || is_linux,
                encoders: vec![
                    EncoderProbe {
                        name: "h264_nvenc".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "hevc_nvenc".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "av1_nvenc".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                ],
            },
            EncoderFamily {
                value: "qsv",
                label: "Intel QSV",
                supported: is_win || is_linux,
                encoders: vec![
                    EncoderProbe {
                        name: "h264_qsv".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "hevc_qsv".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "av1_qsv".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                ],
            },
            EncoderFamily {
                value: "vaapi",
                label: "Linux VAAPI",
                supported: is_linux,
                encoders: vec![
                    EncoderProbe {
                        name: "h264_vaapi".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "hevc_vaapi".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                    EncoderProbe {
                        name: "av1_vaapi".into(),
                        compiled: false,
                        usable: None,
                        error: None,
                    },
                ],
            },
        ];
        Self {
            vaapi_device,
            families: Arc::new(RwLock::new(families)),
            probing: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn update_compiled(&self, compiled: &HashSet<String>) {
        let mut fams = self.families.write().expect("encoding lock");
        for fam in fams.iter_mut() {
            for enc in fam.encoders.iter_mut() {
                enc.compiled = compiled.contains(&enc.name);
            }
        }
    }

    pub async fn verify_available(&self, ffmpeg: String) {
        self.probing.store(true, Ordering::Relaxed);
        let to_test: Vec<(usize, usize, String, &'static str)> = {
            let fams = self.families.read().expect("encoding lock");
            let mut out = Vec::new();
            for (fi, fam) in fams.iter().enumerate() {
                if !fam.supported {
                    continue;
                }
                for (ei, enc) in fam.encoders.iter().enumerate() {
                    if enc.compiled {
                        out.push((fi, ei, enc.name.clone(), fam.value));
                    }
                }
            }
            out
        };

        for (fi, ei, name, family) in to_test {
            let mut args = vec![
                "-hide_banner".to_string(),
                "-nostdin".to_string(),
                "-v".to_string(),
                "error".to_string(),
            ];
            if family == "vaapi" {
                args.extend(["-vaapi_device".into(), self.vaapi_device.clone()]);
            }
            args.extend([
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "color=c=black:s=256x144:d=0.2:r=15".into(),
            ]);
            if family == "vaapi" {
                args.extend(["-vf".into(), "format=nv12,hwupload".into()]);
            } else {
                args.extend(["-pix_fmt".into(), "yuv420p".into()]);
            }
            args.extend([
                "-c:v".into(),
                name.clone(),
                "-f".into(),
                "null".into(),
                "-".into(),
            ]);
            let res = tokio::time::timeout(
                Duration::from_secs(10),
                Command::new(&ffmpeg).args(&args).output(),
            )
            .await;
            let (usable, error) = match res {
                Ok(Ok(out)) if out.status.success() => (true, None),
                Ok(Ok(out)) => (
                    false,
                    Some(
                        String::from_utf8_lossy(&out.stderr)
                            .trim()
                            .chars()
                            .take(300)
                            .collect(),
                    ),
                ),
                Ok(Err(e)) => (false, Some(e.to_string())),
                Err(_) => (false, Some("encoder probe timed out".into())),
            };
            let mut fams = self.families.write().expect("encoding lock");
            fams[fi].encoders[ei].usable = Some(usable);
            fams[fi].encoders[ei].error = error;
        }
        self.probing.store(false, Ordering::Relaxed);
    }

    /// Pick the best usable video encoder for a codec (`h264` / `hevc` / `av1`) given user preference.
    pub fn pick_encoder(&self, selected: &str, codec: &str) -> String {
        let software = match codec {
            "hevc" | "h265" => "libx265",
            "av1" => "libsvtav1",
            _ => "libx264",
        };
        if selected == "software" {
            return software.to_string();
        }
        let prefix = match codec {
            "hevc" | "h265" => "hevc_",
            "av1" => "av1_",
            _ => "h264_",
        };
        let fams = self.families.read().expect("encoding lock");
        for fam in fams.iter() {
            if !fam.supported {
                continue;
            }
            if selected != "auto" && fam.value != selected {
                continue;
            }
            if let Some(enc) = fam
                .encoders
                .iter()
                .find(|e| e.name.starts_with(prefix) && e.compiled && e.usable != Some(false))
            {
                return enc.name.clone();
            }
        }
        software.to_string()
    }

    pub fn status_json(&self, selected: &str) -> Value {
        let fams = self.families.read().expect("encoding lock");
        let list: Vec<Value> = fams
            .iter()
            .map(|f| {
                let encs: Vec<Value> = f
                    .encoders
                    .iter()
                    .map(|e| {
                        json!({
                            "name": e.name,
                            "compiled": e.compiled,
                            "usable": e.usable,
                            "error": e.error,
                        })
                    })
                    .collect();
                json!({
                    "value": f.value,
                    "label": f.label,
                    "supported": f.supported,
                    "encoders": encs,
                })
            })
            .collect();
        json!({
            "selected": selected,
            "vaapi_device": self.vaapi_device,
            "probing": self.probing.load(Ordering::Relaxed),
            "families": list,
        })
    }
}

pub async fn detect_capabilities(ffmpeg: &str) -> FfmpegCapabilities {
    let mut caps = FfmpegCapabilities::default();
    if let Ok(Ok(out)) = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(ffmpeg)
            .args(["-hide_banner", "-filters"])
            .output(),
    )
    .await
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2
                && parts[0].len() <= 4
                && parts[0].chars().all(|c| ".TSC".contains(c))
            {
                caps.filters.insert(parts[1].to_string());
            }
        }
    }
    if let Ok(Ok(out)) = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .output(),
    )
    .await
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[0].len() == 6 {
                caps.encoders.insert(parts[1].to_string());
            }
        }
    }
    if let Ok(Ok(out)) = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(ffmpeg)
            .args(["-hide_banner", "-h", "long"])
            .output(),
    )
    .await
    {
        let text = String::from_utf8_lossy(&out.stdout);
        caps.lossless_rotate = text.contains("-display_rotation");
    }
    caps.tone_mapper = if caps.filters.contains("zscale") && caps.filters.contains("tonemap") {
        "zscale".to_string()
    } else {
        String::new()
    };
    caps.av1_two_pass = caps.encoders.contains("libsvtav1");
    caps
}

pub async fn run_ffprobe_json(
    ffprobe: &str,
    args: &[String],
    timeout_secs: u64,
) -> Result<Value, FfmpegError> {
    let fut = Command::new(ffprobe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), fut)
        .await
        .map_err(|_| FfmpegError::Timeout("ffprobe 超时".into()))?
        .map_err(|e| FfmpegError::Io(e.to_string()))?;
    if !out.status.success() {
        return Err(FfmpegError::Failed {
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    serde_json::from_slice(&out.stdout).map_err(|e| FfmpegError::Io(e.to_string()))
}

pub async fn run_ffmpeg_simple(
    ffmpeg: &str,
    args: &[String],
    cwd: Option<&Path>,
    timeout_secs: u64,
) -> Result<(String, String), FfmpegError> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| FfmpegError::Timeout("ffmpeg 超时".into()))?
        .map_err(|e| FfmpegError::Io(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        return Err(FfmpegError::Failed {
            code: out.status.code().unwrap_or(-1),
            stderr,
        });
    }
    Ok((stdout, stderr))
}

#[cfg(unix)]
fn signal_child(pid: u32, stop: bool) {
    let sig = if stop { "-STOP" } else { "-CONT" };
    let _ = std::process::Command::new("kill")
        .args([sig, &pid.to_string()])
        .status();
}

#[cfg(not(unix))]
fn signal_child(_pid: u32, _stop: bool) {}

/// Run FFmpeg with `-progress pipe:1`, streaming progress [0.0..1.0], supporting pause/resume,
/// cancellation, and inactivity stall timeout.
pub async fn run_ffmpeg_progress<F>(
    ffmpeg: &str,
    args: &[String],
    total_duration: f64,
    stall_timeout_secs: u64,
    control: &JobControl,
    cwd: Option<&Path>,
    mut on_progress: F,
) -> Result<String, FfmpegError>
where
    F: FnMut(f64),
{
    if control.is_canceled() {
        return Err(FfmpegError::Canceled);
    }
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-y",
        "-progress",
        "pipe:1",
        "-nostats",
    ])
    .args(args)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().map_err(|e| FfmpegError::Io(e.to_string()))?;
    let pid = child.id();

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = String::new();
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line).await {
            if n == 0 {
                break;
            }
            if buf.len() < 64 * 1024 {
                buf.push_str(&line);
            }
            line.clear();
        }
        buf
    });

    let mut out_reader = BufReader::new(stdout).lines();
    let mut last_activity = Instant::now();
    let mut currently_paused = false;

    loop {
        if control.is_canceled() {
            if currently_paused && let Some(p) = pid {
                signal_child(p, false);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(FfmpegError::Canceled);
        }

        let want_pause = control.is_paused();
        if want_pause != currently_paused {
            if let Some(p) = pid {
                signal_child(p, want_pause);
            }
            currently_paused = want_pause;
            if !currently_paused {
                last_activity = Instant::now();
            }
        }

        if currently_paused {
            tokio::time::sleep(Duration::from_millis(150)).await;
            continue;
        }

        match tokio::time::timeout(Duration::from_millis(250), out_reader.next_line()).await {
            Ok(Ok(Some(line))) => {
                last_activity = Instant::now();
                if let Some(val) = line.strip_prefix("out_time_us=")
                    && let Ok(us) = val.trim().parse::<i64>()
                    && total_duration > 0.0
                {
                    let ratio = ((us as f64 / 1_000_000.0) / total_duration).clamp(0.0, 0.99);
                    on_progress(ratio);
                } else if line.trim() == "progress=end" {
                    on_progress(1.0);
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) => break,
            Err(_) => {
                if stall_timeout_secs > 0 && last_activity.elapsed().as_secs() >= stall_timeout_secs
                {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(FfmpegError::Timeout(format!(
                        "连续 {stall_timeout_secs} 秒无编码进展"
                    )));
                }
            }
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| FfmpegError::Io(e.to_string()))?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if control.is_canceled() {
        return Err(FfmpegError::Canceled);
    }
    if !status.success() {
        return Err(FfmpegError::Failed {
            code: status.code().unwrap_or(-1),
            stderr: stderr_text,
        });
    }
    Ok(stderr_text)
}
