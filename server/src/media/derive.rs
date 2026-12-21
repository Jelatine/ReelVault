//! Media derivation & analysis: frame extraction, waveform, preview, sprite+VTT,
//! playable/HEVC remux, HLS adaptive ladder, integrity check, scene/crop/silence detection,
//! perceptual video fingerprinting, and frame timing index.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

use crate::media::{
    ffmpeg::{EncodingRuntime, FfmpegError, JobControl, run_ffmpeg_progress, run_ffmpeg_simple},
    probe::MediaInfo,
    timing::parse_timing,
};

pub fn even(n: i64) -> i64 {
    let v = n.max(2);
    v - (v % 2)
}

pub fn scaled_height(info: &MediaInfo, width: i64) -> i64 {
    if info.width <= 0 || info.height <= 0 {
        return even((width * 9) / 16);
    }
    even(((info.height as f64 / info.width as f64) * width as f64).round() as i64)
}

pub fn normalize_vf(info: &MediaInfo, extra: Option<&str>) -> String {
    let mut parts = Vec::new();
    if info.is_interlaced() {
        parts.push("bwdif=mode=send_frame:parity=auto:deint=interlaced".to_string());
    }
    if info.is_hdr() {
        parts.push(
            "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p"
                .to_string(),
        );
    }
    if let Some(ex) = extra
        && !ex.is_empty()
    {
        parts.push(ex.to_string());
    }
    parts.join(",")
}

pub const POSTER_WIDTH: i64 = 640;

pub fn default_cover_time(info: &MediaInfo) -> f64 {
    if info.duration > 1.0 {
        ((info.duration * 0.1).min(10.0) * 1000.0).round() / 1000.0
    } else {
        0.0
    }
}

pub async fn extract_frame(
    ffmpeg: &str,
    src: &Path,
    time: f64,
    out: &Path,
    info: Option<&MediaInfo>,
) -> Result<(), FfmpegError> {
    extract_frame_scaled(ffmpeg, src, time, out, info, None).await
}

async fn extract_frame_scaled(
    ffmpeg: &str,
    src: &Path,
    time: f64,
    out: &Path,
    info: Option<&MediaInfo>,
    max_width: Option<i64>,
) -> Result<(), FfmpegError> {
    let clamped = match info {
        Some(i) if i.duration > 0.0 => time.clamp(0.0, (i.duration - 0.05).max(0.0)),
        _ => time.max(0.0),
    };
    let mut args = vec![
        "-y".into(),
        "-ss".into(),
        format!("{clamped:.3}"),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-map".into(),
        "0:v:0".into(),
        "-frames:v".into(),
        "1".into(),
    ];
    let scale = max_width.and_then(|w| {
        if info.is_none_or(|i| i.width <= 0 || i.width > w) {
            Some(format!("scale='min({w},iw)':-2"))
        } else {
            None
        }
    });
    let vf = match info {
        Some(i) => normalize_vf(i, scale.as_deref()),
        None => scale.unwrap_or_default(),
    };
    if !vf.is_empty() {
        args.extend(["-vf".into(), vf]);
    }
    args.extend(["-q:v".into(), "2".into(), out.to_string_lossy().to_string()]);
    run_ffmpeg_simple(ffmpeg, &args, None, 60).await?;
    let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        let _ = fs::remove_file(out);
        return Err(FfmpegError::Io("未生成视频帧".into()));
    }
    Ok(())
}

pub async fn make_poster(
    ffmpeg: &str,
    src: &Path,
    time: f64,
    out: &Path,
    info: &MediaInfo,
) -> Result<f64, FfmpegError> {
    let clamped = if info.duration > 0.0 {
        time.clamp(0.0, (info.duration - 0.05).max(0.0))
    } else {
        time.max(0.0)
    };
    let parent = out.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| FfmpegError::Io(e.to_string()))?;
    let tmp = parent.join(format!(".poster-{}.jpg", uuid::Uuid::new_v4().simple()));

    match extract_frame_scaled(ffmpeg, src, clamped, &tmp, Some(info), Some(POSTER_WIDTH)).await {
        Ok(()) => {
            fs::rename(&tmp, out).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                FfmpegError::Io(e.to_string())
            })?;
            Ok((clamped * 1000.0).round() / 1000.0)
        }
        Err(first_err) => {
            let _ = fs::remove_file(&tmp);
            if clamped > 0.0 {
                extract_frame_scaled(ffmpeg, src, 0.0, &tmp, Some(info), Some(POSTER_WIDTH))
                    .await?;
                fs::rename(&tmp, out).map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    FfmpegError::Io(e.to_string())
                })?;
                Ok(0.0)
            } else {
                Err(first_err)
            }
        }
    }
}

pub async fn make_waveform(
    ffmpeg: &str,
    src: &Path,
    duration: f64,
    out: &Path,
) -> Result<(), FfmpegError> {
    let buckets = 1000usize;
    let samples_per_bucket = ((duration.max(0.5) * 48_000.0) / buckets as f64)
        .round()
        .max(64.0) as u64;
    let af = format!(
        "aresample=48000,asetnsamples=n={samples_per_bucket}:p=0,astats=metadata=1:reset=1,ametadata=print:key=lavfi.astats.Overall.Peak_level:file=-"
    );
    let args = vec![
        "-vn".into(),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-af".into(),
        af,
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let (stdout, _) = run_ffmpeg_simple(ffmpeg, &args, None, 120).await?;
    let mut peaks = Vec::new();
    for line in stdout.lines() {
        if let Some(val) = line.strip_prefix("lavfi.astats.Overall.Peak_level=") {
            let db: f64 = val.trim().parse().unwrap_or(-100.0);
            let lin = if db.is_finite() && db > -96.0 {
                10f64.powf(db / 20.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            peaks.push((lin * 1000.0).round() / 1000.0);
        }
    }
    if peaks.is_empty() {
        peaks.push(0.0);
    }
    let payload = json!({ "peaks": peaks, "duration": duration });
    fs::write(out, payload.to_string()).map_err(|e| FfmpegError::Io(e.to_string()))?;
    Ok(())
}

pub async fn make_preview(
    ffmpeg: &str,
    src: &Path,
    info: &MediaInfo,
    out: &Path,
    control: &JobControl,
) -> Result<(), FfmpegError> {
    let w = 480;
    let h = scaled_height(info, w);
    let scale = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,fps=15"
    );
    let vf = normalize_vf(info, Some(&scale));
    let clip_dur = info.duration.clamp(0.5, 4.0);
    let start = if info.duration > 6.0 {
        info.duration * 0.15
    } else {
        0.0
    };

    let args = vec![
        "-ss".into(),
        format!("{start:.3}"),
        "-t".into(),
        format!("{clip_dur:.3}"),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-an".into(),
        "-vf".into(),
        vf,
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        "28".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-movflags".into(),
        "+faststart".into(),
        out.to_string_lossy().to_string(),
    ];
    run_ffmpeg_progress(ffmpeg, &args, clip_dur, 120, control, None, |_| {}).await?;
    Ok(())
}

fn format_vtt_ts(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let h = total_ms / 3_600_000;
    let m = (total_ms % 3_600_000) / 60_000;
    let s = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

pub async fn make_sprite(
    ffmpeg: &str,
    src: &Path,
    info: &MediaInfo,
    sprite_jpg: &Path,
    vtt_path: &Path,
    sprite_url: &str,
) -> Result<(), FfmpegError> {
    let dur = info.duration.max(0.5);
    let count = ((dur / 5.0).ceil() as usize).clamp(4, 100);
    let cols = 10usize.min(count);
    let rows = count.div_ceil(cols);
    let tw = 160i64;
    let th = scaled_height(info, tw);
    let interval = dur / count as f64;
    let fps = 1.0 / interval.max(0.05);

    let filter = format!(
        "fps={fps:.6},scale={tw}:{th}:force_original_aspect_ratio=decrease,pad={tw}:{th}:(ow-iw)/2:(oh-ih)/2,tile={cols}x{rows}"
    );
    let vf = normalize_vf(info, Some(&filter));
    let args = vec![
        "-y".into(),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-vf".into(),
        vf,
        "-frames:v".into(),
        "1".into(),
        "-q:v".into(),
        "5".into(),
        sprite_jpg.to_string_lossy().to_string(),
    ];
    run_ffmpeg_simple(ffmpeg, &args, None, 300).await?;

    let mut vtt = String::from("WEBVTT\n\n");
    for i in 0..count {
        let start = i as f64 * interval;
        let end = ((i + 1) as f64 * interval).min(dur);
        let x = (i % cols) as i64 * tw;
        let y = (i / cols) as i64 * th;
        vtt.push_str(&format!(
            "{} --> {}\n{sprite_url}#xywh={x},{y},{tw},{th}\n\n",
            format_vtt_ts(start),
            format_vtt_ts(end),
        ));
    }
    fs::write(vtt_path, vtt).map_err(|e| FfmpegError::Io(e.to_string()))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn make_playable<F>(
    ffmpeg: &str,
    src: &Path,
    info: &MediaInfo,
    out: &Path,
    hevc_remux: bool,
    encoding: &EncodingRuntime,
    selected_encoder: &str,
    stall_timeout: u64,
    control: &JobControl,
    on_progress: F,
) -> Result<(), FfmpegError>
where
    F: FnMut(f64),
{
    if hevc_remux && info.video_codec == "hevc" && !info.is_hdr() {
        let args = vec![
            "-i".into(),
            src.to_string_lossy().to_string(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into(),
            "-c:v".into(),
            "copy".into(),
            "-tag:v".into(),
            "hvc1".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "160k".into(),
            "-movflags".into(),
            "+faststart".into(),
            out.to_string_lossy().to_string(),
        ];
        run_ffmpeg_progress(
            ffmpeg,
            &args,
            info.duration,
            stall_timeout,
            control,
            None,
            on_progress,
        )
        .await?;
        return Ok(());
    }

    let enc = encoding.pick_encoder(selected_encoder, "h264");
    let vf = normalize_vf(info, None);
    let mut args = vec![
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a:0?".into(),
    ];
    if !vf.is_empty() {
        args.extend(["-vf".into(), vf]);
    }
    args.extend([
        "-c:v".into(),
        enc.clone(),
        "-pix_fmt".into(),
        "yuv420p".into(),
    ]);
    if enc == "libx264" {
        args.extend([
            "-crf".into(),
            "21".into(),
            "-preset".into(),
            "medium".into(),
        ]);
    } else if enc.ends_with("_videotoolbox") {
        args.extend(["-q:v".into(), "65".into()]);
    }
    args.extend([
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "160k".into(),
        "-movflags".into(),
        "+faststart".into(),
        out.to_string_lossy().to_string(),
    ]);

    let res = run_ffmpeg_progress(
        ffmpeg,
        &args,
        info.duration,
        stall_timeout,
        control,
        None,
        on_progress,
    )
    .await;
    if res.is_err() && enc != "libx264" && !control.is_canceled() {
        // Fallback to software libx264 cleanly.
        let mut sw = vec![
            "-i".into(),
            src.to_string_lossy().to_string(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into(),
        ];
        let vf2 = normalize_vf(info, None);
        if !vf2.is_empty() {
            sw.extend(["-vf".into(), vf2]);
        }
        sw.extend([
            "-c:v".into(),
            "libx264".into(),
            "-crf".into(),
            "21".into(),
            "-preset".into(),
            "medium".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "160k".into(),
            "-movflags".into(),
            "+faststart".into(),
            out.to_string_lossy().to_string(),
        ]);
        run_ffmpeg_progress(
            ffmpeg,
            &sw,
            info.duration,
            stall_timeout,
            control,
            None,
            |_| {},
        )
        .await?;
        return Ok(());
    }
    res.map(|_| ())
}

pub async fn make_hls<F>(
    ffmpeg: &str,
    src: &Path,
    info: &MediaInfo,
    out_dir: &Path,
    stall_timeout: u64,
    control: &JobControl,
    mut on_progress: F,
) -> Result<Vec<Value>, FfmpegError>
where
    F: FnMut(f64),
{
    fs::create_dir_all(out_dir).map_err(|e| FfmpegError::Io(e.to_string()))?;
    let short = info.width.min(info.height).max(360);
    let ladder: Vec<(i64, u64)> = [
        (360, 800_000),
        (720, 2_800_000),
        (1080, 5_500_000),
        (1440, 10_000_000),
        (2160, 18_000_000),
    ]
    .into_iter()
    .filter(|(s, _)| *s <= short || *s == 360)
    .collect();

    let total_tiers = ladder.len().max(1) as f64;
    let mut renditions = Vec::new();
    let mut master = String::from("#EXTM3U\n#EXT-X-VERSION:3\n");

    for (idx, (tier_short, bw)) in ladder.into_iter().enumerate() {
        let is_portrait = info.height > info.width;
        let (tw, th) = if is_portrait {
            let w = even(tier_short);
            let h =
                even(((info.height as f64 / info.width.max(1) as f64) * w as f64).round() as i64);
            (w, h)
        } else {
            let h = even(tier_short);
            let w =
                even(((info.width as f64 / info.height.max(1) as f64) * h as f64).round() as i64);
            (w, h)
        };
        let tier_dir = out_dir.join(format!("v{idx}"));
        fs::create_dir_all(&tier_dir).map_err(|e| FfmpegError::Io(e.to_string()))?;
        let playlist = tier_dir.join("index.m3u8");
        let seg_pat = tier_dir.join("seg_%05d.ts");

        let scale = format!("scale={tw}:{th}");
        let vf = normalize_vf(info, Some(&scale));
        let args = vec![
            "-i".into(),
            src.to_string_lossy().to_string(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into(),
            "-vf".into(),
            vf,
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-crf".into(),
            "23".into(),
            "-maxrate".into(),
            bw.to_string(),
            "-bufsize".into(),
            (bw * 2).to_string(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-g".into(),
            "60".into(),
            "-keyint_min".into(),
            "60".into(),
            "-sc_threshold".into(),
            "0".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "128k".into(),
            "-hls_time".into(),
            "4".into(),
            "-hls_playlist_type".into(),
            "vod".into(),
            "-hls_segment_filename".into(),
            seg_pat.to_string_lossy().to_string(),
            playlist.to_string_lossy().to_string(),
        ];

        run_ffmpeg_progress(
            ffmpeg,
            &args,
            info.duration,
            stall_timeout,
            control,
            None,
            |p| on_progress((idx as f64 + p) / total_tiers),
        )
        .await?;

        master.push_str(&format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={bw},RESOLUTION={tw}x{th},CODECS=\"avc1.640028,mp4a.40.2\"\nv{idx}/index.m3u8\n"
        ));
        renditions.push(json!({
            "name": format!("{tier_short}p"),
            "width": tw,
            "height": th,
            "bandwidth": bw,
            "codec": "h264",
        }));
    }

    fs::write(out_dir.join("master.m3u8"), master).map_err(|e| FfmpegError::Io(e.to_string()))?;
    Ok(renditions)
}

pub async fn check_integrity(
    ffmpeg: &str,
    src: &Path,
    duration: f64,
    control: &JobControl,
) -> Result<Value, FfmpegError> {
    let args = vec![
        "-v".into(),
        "error".into(),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a:0?".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let res = run_ffmpeg_progress(ffmpeg, &args, duration, 600, control, None, |_| {}).await;
    let (aborted, stderr) = match res {
        Ok(err) => (false, err),
        Err(FfmpegError::Canceled) => return Err(FfmpegError::Canceled),
        Err(FfmpegError::Failed { stderr, .. }) => (true, stderr),
        Err(e) => return Err(e),
    };
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    let sample: Vec<String> = lines.iter().take(20).cloned().collect();
    Ok(json!({
        "errors": lines.len(),
        "aborted": aborted,
        "sample": sample,
        "checked_at": chrono::Utc::now().to_rfc3339(),
    }))
}

pub async fn detect_scenes(
    ffmpeg: &str,
    src: &Path,
    duration: f64,
    threshold: f64,
    min_interval: f64,
    control: &JobControl,
) -> Result<Vec<Value>, FfmpegError> {
    let vf = format!("select='gt(scene,{threshold:.3})',showinfo");
    let args = vec![
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-vf".into(),
        vf,
        "-vsync".into(),
        "vfr".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let stderr = run_ffmpeg_progress(ffmpeg, &args, duration, 600, control, None, |_| {}).await?;
    let mut cuts = Vec::new();
    let mut last_t = -min_interval;
    for line in stderr.lines() {
        if let Some(pos) = line.find("pts_time:") {
            let rest = &line[pos + 9..];
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Ok(t) = token.parse::<f64>()
                && t > 0.0
                && t < duration
                && (t - last_t) >= min_interval
            {
                last_t = t;
                cuts.push(json!({ "time": (t * 1000.0).round() / 1000.0, "score": threshold }));
            }
        }
    }
    Ok(cuts)
}

pub async fn detect_crop(ffmpeg: &str, src: &Path, duration: f64) -> Result<Value, FfmpegError> {
    let points = if duration > 8.0 {
        (1..=6)
            .map(|i| duration * (i as f64) / 7.0)
            .collect::<Vec<_>>()
    } else {
        vec![0.0]
    };
    let mut best: Option<(i64, i64, i64, i64)> = None;
    for pt in points {
        let args = vec![
            "-ss".into(),
            format!("{pt:.3}"),
            "-i".into(),
            src.to_string_lossy().to_string(),
            "-t".into(),
            "0.5".into(),
            "-vf".into(),
            "cropdetect=24:2:0".into(),
            "-f".into(),
            "null".into(),
            "-".into(),
        ];
        if let Ok((_, stderr)) = run_ffmpeg_simple(ffmpeg, &args, None, 30).await {
            for line in stderr.lines() {
                if let Some(pos) = line.find("crop=") {
                    let spec = line[pos + 5..].split_whitespace().next().unwrap_or("");
                    let nums: Vec<i64> = spec.split(':').filter_map(|p| p.parse().ok()).collect();
                    if nums.len() == 4 && nums[0] > 0 && nums[1] > 0 {
                        best = Some(match best {
                            None => (nums[0], nums[1], nums[2], nums[3]),
                            Some((bw, bh, bx, by)) => {
                                let x0 = bx.min(nums[2]);
                                let y0 = by.min(nums[3]);
                                let x1 = (bx + bw).max(nums[2] + nums[0]);
                                let y1 = (by + bh).max(nums[3] + nums[1]);
                                (x1 - x0, y1 - y0, x0, y0)
                            }
                        });
                    }
                }
            }
        }
    }
    match best {
        Some((w, h, x, y)) => Ok(json!({ "width": w, "height": h, "x": x, "y": y })),
        None => Ok(json!({ "width": 0, "height": 0, "x": 0, "y": 0 })),
    }
}

pub async fn detect_silence(
    ffmpeg: &str,
    src: &Path,
    duration: f64,
    noise_db: f64,
    min_duration: f64,
    padding: f64,
    control: &JobControl,
) -> Result<Value, FfmpegError> {
    let af = format!("silencedetect=noise={noise_db}dB:d={min_duration}");
    let args = vec![
        "-vn".into(),
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-af".into(),
        af,
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let stderr = run_ffmpeg_progress(ffmpeg, &args, duration, 600, control, None, |_| {}).await?;
    let mut silences: Vec<(f64, f64)> = Vec::new();
    let mut cur_start: Option<f64> = None;
    for line in stderr.lines() {
        if let Some(pos) = line.find("silence_start:") {
            let tok = line[pos + 14..].split_whitespace().next().unwrap_or("");
            cur_start = tok.parse().ok();
        } else if let Some(pos) = line.find("silence_end:") {
            let tok = line[pos + 12..].split_whitespace().next().unwrap_or("");
            if let (Some(s), Ok(e)) = (cur_start.take(), tok.parse::<f64>()) {
                silences.push((s.max(0.0), e.min(duration)));
            }
        }
    }
    if let Some(s) = cur_start {
        silences.push((s.max(0.0), duration));
    }

    let mut segments = Vec::new();
    let mut cursor = 0.0;
    for (s, e) in silences {
        let keep_end = (s + padding).min(duration);
        if keep_end > cursor + 0.05 {
            segments.push(json!({
                "start": (cursor * 1000.0).round() / 1000.0,
                "end": (keep_end * 1000.0).round() / 1000.0,
            }));
        }
        cursor = (e - padding).max(cursor);
    }
    if duration > cursor + 0.05 {
        segments.push(json!({
            "start": (cursor * 1000.0).round() / 1000.0,
            "end": (duration * 1000.0).round() / 1000.0,
        }));
    }
    Ok(json!({ "segments": segments }))
}

pub fn sha256_file(path: &Path) -> Result<String, FfmpegError> {
    let mut f = fs::File::open(path).map_err(|e| FfmpegError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| FfmpegError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub async fn load_or_build_timing(
    ffprobe: &str,
    src: &Path,
    cache_path: &Path,
    sig: &Value,
) -> Result<(Vec<f64>, Vec<f64>), FfmpegError> {
    if let Ok(raw) = fs::read_to_string(cache_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.get("signature") == Some(sig)
        && let (Some(f), Some(k)) = (
            val.get("frames")
                .and_then(|v| serde_json::from_value::<Vec<f64>>(v.clone()).ok()),
            val.get("keyframes")
                .and_then(|v| serde_json::from_value::<Vec<f64>>(v.clone()).ok()),
        )
    {
        return Ok((f, k));
    }

    let args = vec![
        "-v".into(),
        "error".into(),
        "-select_streams".into(),
        "v:0".into(),
        "-show_entries".into(),
        "format=start_time:frame=best_effort_timestamp_time,key_frame".into(),
        "-of".into(),
        "json".into(),
        src.to_string_lossy().to_string(),
    ];
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(ffprobe).args(&args).output(),
    )
    .await
    .map_err(|_| FfmpegError::Timeout("帧索引提取超时".into()))?
    .map_err(|e| FfmpegError::Io(e.to_string()))?;

    if !out.status.success() {
        return Err(FfmpegError::Failed {
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    let (frames, keys) = parse_timing(&out.stdout).map_err(|e| FfmpegError::Io(e.to_string()))?;
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let cached = json!({ "signature": sig, "frames": frames, "keyframes": keys });
    let _ = fs::write(cache_path, cached.to_string());
    Ok((frames, keys))
}
