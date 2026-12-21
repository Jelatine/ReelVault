//! Full FFmpeg video edit executor: plans and executes all 18 edit operations, validates
//! outputs, evaluates optional VMAF/SSIM quality, and persists new/replaced videos or exports.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::{
    auth::format_sqlite_dt,
    config::Settings,
    jobs::{JobManager, JobRow},
    library::{VideoRow, get_video},
    locations::{encode_path, library_root},
    media::{
        derive::{even, normalize_vf},
        ffmpeg::{FfmpegError, JobControl, run_ffmpeg_progress, run_ffmpeg_simple},
        ops::{EditOp, OutputOptions, atempo_chain, crf_for_quality},
        probe::{MediaInfo, probe_file},
    },
};

fn rotate_vf(angle: i64, flip: &str) -> Vec<String> {
    let mut parts = Vec::new();
    match angle {
        90 => parts.push("transpose=1".to_string()),
        180 => parts.push("transpose=1,transpose=1".to_string()),
        270 => parts.push("transpose=2".to_string()),
        _ => {}
    }
    match flip {
        "horizontal" => parts.push("hflip".to_string()),
        "vertical" => parts.push("vflip".to_string()),
        _ => {}
    }
    parts
}

fn svt_preset(preset: &str) -> &'static str {
    match preset {
        "ultrafast" => "10",
        "veryfast" => "9",
        "faster" => "8",
        "fast" => "7",
        "slow" => "4",
        _ => "6",
    }
}

fn append_video_codec_args(
    args: &mut Vec<String>,
    codec: &str,
    crf: u8,
    preset: &str,
    bitrate_kbps: Option<u64>,
) {
    match codec {
        "h265" | "hevc" => {
            args.extend([
                "-c:v".into(),
                "libx265".into(),
                "-tag:v".into(),
                "hvc1".into(),
            ]);
            if let Some(br) = bitrate_kbps {
                args.extend(["-b:v".into(), format!("{br}k")]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
            args.extend([
                "-preset".into(),
                preset.into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        "av1" => {
            args.extend(["-c:v".into(), "libsvtav1".into()]);
            if let Some(br) = bitrate_kbps {
                args.extend(["-b:v".into(), format!("{br}k")]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
            args.extend([
                "-preset".into(),
                svt_preset(preset).into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
        _ => {
            args.extend(["-c:v".into(), "libx264".into()]);
            if let Some(br) = bitrate_kbps {
                args.extend(["-b:v".into(), format!("{br}k")]);
            } else {
                args.extend(["-crf".into(), crf.to_string()]);
            }
            args.extend([
                "-preset".into(),
                preset.into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
    }
}

fn position_expr(
    position: &str,
    x_pct: f64,
    y_pct: f64,
    margin_pct: f64,
    is_drawtext: bool,
) -> (String, String) {
    let (mw, mh) = if is_drawtext { ("w", "h") } else { ("W", "H") };
    let (ow, oh) = if is_drawtext {
        ("text_w", "text_h")
    } else {
        ("w", "h")
    };
    let m = margin_pct / 100.0;
    match position {
        "top-left" => (format!("{mw}*{m:.4}"), format!("{mh}*{m:.4}")),
        "top-right" => (format!("{mw}-{ow}-{mw}*{m:.4}"), format!("{mh}*{m:.4}")),
        "bottom-left" => (format!("{mw}*{m:.4}"), format!("{mh}-{oh}-{mh}*{m:.4}")),
        "center" => (format!("({mw}-{ow})/2"), format!("({mh}-{oh})/2")),
        "custom" => (
            format!("({mw}-{ow})*{:.4}", x_pct / 100.0),
            format!("({mh}-{oh})*{:.4}", y_pct / 100.0),
        ),
        _ => (
            format!("{mw}-{ow}-{mw}*{m:.4}"),
            format!("{mh}-{oh}-{mh}*{m:.4}"),
        ),
    }
}

fn asset_path(
    mgr: &JobManager,
    settings: &Settings,
    asset_id: &str,
) -> Result<PathBuf, FfmpegError> {
    let rel: Option<String> = mgr
        .db
        .read(|conn| {
            conn.query_row(
                "SELECT file_path FROM media_assets WHERE id = ?1",
                [asset_id],
                |r| r.get(0),
            )
            .optional()
        })
        .map_err(|e| FfmpegError::Io(e.to_string()))?;
    let rel = rel.ok_or_else(|| FfmpegError::Io("引用的素材不存在".into()))?;
    let p = settings.resolve_media_path(&rel);
    if !p.is_file() {
        return Err(FfmpegError::Io("引用的素材文件缺失".into()));
    }
    Ok(p)
}

async fn measure_quality(ffmpeg: &str, src: &Path, out: &Path, has_vmaf: bool) -> Option<Value> {
    let (metric, filter) = if has_vmaf {
        (
            "vmaf",
            "[0:v][1:v]scale2ref[ref][dist];[dist][ref]libvmaf=n_subsample=5",
        )
    } else {
        ("ssim", "[0:v][1:v]scale2ref[ref][dist];[dist][ref]ssim")
    };
    let args = vec![
        "-i".into(),
        src.to_string_lossy().to_string(),
        "-i".into(),
        out.to_string_lossy().to_string(),
        "-lavfi".into(),
        filter.into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let (_, stderr) = run_ffmpeg_simple(ffmpeg, &args, None, 300).await.ok()?;
    for line in stderr.lines().rev() {
        if metric == "vmaf"
            && let Some(pos) = line.find("VMAF score:")
        {
            let tok = line[pos + 11..].split_whitespace().next()?;
            if let Ok(score) = tok.parse::<f64>() {
                return Some(json!({ "metric": "vmaf", "score": (score * 100.0).round() / 100.0 }));
            }
        }
        if metric == "ssim"
            && let Some(pos) = line.find("All:")
        {
            let tok = line[pos + 4..].split_whitespace().next()?;
            if let Ok(score) = tok.parse::<f64>() {
                return Some(
                    json!({ "metric": "ssim", "score": (score * 10000.0).round() / 10000.0 }),
                );
            }
        }
    }
    None
}

async fn validate_output_media(
    ffprobe: &str,
    path: &Path,
    is_download_only: bool,
) -> Result<Option<MediaInfo>, FfmpegError> {
    let meta = fs::metadata(path).map_err(|_| FfmpegError::Io("输出文件未生成".into()))?;
    if meta.len() == 0 {
        return Err(FfmpegError::Io("输出文件为空".into()));
    }
    if is_download_only {
        return Ok(None);
    }
    let info = probe_file(ffprobe, path).await?;
    if info.width <= 0 || info.height <= 0 || info.duration <= 0.0 {
        return Err(FfmpegError::Io("输出视频校验失败：无效尺寸或时长".into()));
    }
    Ok(Some(info))
}

pub async fn execute_edit(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
) -> Result<(), FfmpegError> {
    let settings = mgr.settings.read().expect("settings lock").clone();
    let edit_val = job
        .params
        .get("edit")
        .ok_or_else(|| FfmpegError::Io("缺少编辑参数".into()))?;
    let edit: EditOp = serde_json::from_value(edit_val.clone())
        .map_err(|e| FfmpegError::Io(format!("编辑参数解析失败：{e}")))?;
    edit.validate().map_err(FfmpegError::Io)?;

    let output_opts: OutputOptions = job
        .params
        .get("output")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let mut sources: Vec<(VideoRow, PathBuf, MediaInfo)> = Vec::new();
    for vid in &job.video_ids {
        let video = mgr
            .db
            .read(|conn| Ok(get_video(conn, vid, true)))
            .map_err(|e| FfmpegError::Io(e.to_string()))?
            .map_err(|_| FfmpegError::Io("源视频不存在".into()))?;
        let path = settings.resolve_media_path(&video.file_path);
        let info = probe_file(&settings.ffprobe, &path).await?;
        sources.push((video, path, info));
    }
    if sources.is_empty() {
        return Err(FfmpegError::Io("缺少源视频".into()));
    }

    let work_dir = settings.tmp_dir().join(format!("job-{}", job.id));
    fs::create_dir_all(&work_dir).map_err(|e| FfmpegError::Io(e.to_string()))?;

    let res = run_edit_inner(
        mgr,
        job,
        ctrl,
        &settings,
        &edit,
        &output_opts,
        &sources,
        &work_dir,
    )
    .await;
    let _ = fs::remove_dir_all(&work_dir);
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_edit_inner(
    mgr: &JobManager,
    job: &JobRow,
    ctrl: &JobControl,
    settings: &Settings,
    edit: &EditOp,
    output_opts: &OutputOptions,
    sources: &[(VideoRow, PathBuf, MediaInfo)],
    work_dir: &Path,
) -> Result<(), FfmpegError> {
    let (primary_video, primary_src, primary_info) = &sources[0];
    let stall = settings.ffmpeg_stall_timeout;
    let ffmpeg = &settings.ffmpeg;

    let out_ext = match edit {
        EditOp::Convert { format } => format.as_str(),
        EditOp::ExtractAudio { format } => format.as_str(),
        EditOp::Animation { format, .. } => format.as_str(),
        EditOp::Repair {} => {
            if primary_info.container == "mp4" {
                "mp4"
            } else {
                "mkv"
            }
        }
        _ => "mp4",
    };
    let out_path = work_dir.join(format!("output.{out_ext}"));
    let mut should_measure_quality = false;

    match edit {
        EditOp::Trim {
            segments,
            mode,
            crf,
        } => {
            let total_dur: f64 = segments.iter().map(|s| (s.end - s.start).max(0.05)).sum();
            if mode == "fast" {
                let mut part_paths = Vec::new();
                for (idx, seg) in segments.iter().enumerate() {
                    let p = work_dir.join(format!("seg_{idx}.mp4"));
                    let args = vec![
                        "-ss".into(),
                        format!("{:.3}", seg.start),
                        "-t".into(),
                        format!("{:.3}", (seg.end - seg.start).max(0.05)),
                        "-i".into(),
                        primary_src.to_string_lossy().to_string(),
                        "-c".into(),
                        "copy".into(),
                        "-avoid_negative_ts".into(),
                        "make_zero".into(),
                        p.to_string_lossy().to_string(),
                    ];
                    run_ffmpeg_progress(
                        ffmpeg,
                        &args,
                        seg.end - seg.start,
                        stall,
                        ctrl,
                        None,
                        |_| {},
                    )
                    .await?;
                    part_paths.push(p);
                }
                if part_paths.len() == 1 {
                    fs::rename(&part_paths[0], &out_path)
                        .map_err(|e| FfmpegError::Io(e.to_string()))?;
                } else {
                    let list_file = work_dir.join("concat.txt");
                    let content: String = part_paths
                        .iter()
                        .map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''")))
                        .collect();
                    fs::write(&list_file, content).map_err(|e| FfmpegError::Io(e.to_string()))?;
                    let args = vec![
                        "-f".into(),
                        "concat".into(),
                        "-safe".into(),
                        "0".into(),
                        "-i".into(),
                        list_file.to_string_lossy().to_string(),
                        "-c".into(),
                        "copy".into(),
                        "-movflags".into(),
                        "+faststart".into(),
                        out_path.to_string_lossy().to_string(),
                    ];
                    run_ffmpeg_progress(ffmpeg, &args, total_dur, stall, ctrl, None, |p| {
                        mgr.update_progress(&job.id, p, Some("正在快速拼接"))
                    })
                    .await?;
                }
            } else {
                // Precise (and smart fallback) multi-segment trim with exact frame cutting.
                let mut fc = Vec::new();
                let mut concat_inputs = String::new();
                let norm = normalize_vf(primary_info, None);
                for (i, seg) in segments.iter().enumerate() {
                    let v_prefix = if norm.is_empty() {
                        String::new()
                    } else {
                        format!("{norm},")
                    };
                    fc.push(format!(
                        "[0:v]{v_prefix}trim=start={:.3}:end={:.3},setpts=PTS-STARTPTS[v{i}]",
                        seg.start, seg.end
                    ));
                    if primary_info.has_audio {
                        fc.push(format!(
                            "[0:a]atrim=start={:.3}:end={:.3},asetpts=PTS-STARTPTS[a{i}]",
                            seg.start, seg.end
                        ));
                        concat_inputs.push_str(&format!("[v{i}][a{i}]"));
                    } else {
                        concat_inputs.push_str(&format!("[v{i}]"));
                    }
                }
                let n = segments.len();
                let a_flag = if primary_info.has_audio { 1 } else { 0 };
                let out_labels = if primary_info.has_audio {
                    "[vout][aout]"
                } else {
                    "[vout]"
                };
                fc.push(format!(
                    "{concat_inputs}concat=n={n}:v=1:a={a_flag}{out_labels}"
                ));

                let mut args = vec![
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-filter_complex".into(),
                    fc.join(";"),
                    "-map".into(),
                    "[vout]".into(),
                ];
                if primary_info.has_audio {
                    args.extend(["-map".into(), "[aout]".into()]);
                }
                append_video_codec_args(&mut args, "h264", *crf, "medium", None);
                if primary_info.has_audio {
                    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "160k".into()]);
                }
                args.extend([
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
                run_ffmpeg_progress(ffmpeg, &args, total_dur, stall, ctrl, None, |p| {
                    mgr.update_progress(&job.id, p, Some("正在精确剪辑"))
                })
                .await?;
            }
        }

        EditOp::Rotate {
            angle,
            flip,
            crf,
            mode,
        } => {
            let lossless_ok = mode == "auto"
                && flip == "none"
                && matches!(primary_info.container.as_str(), "mp4" | "mov")
                && mgr.capabilities.read().expect("caps lock").lossless_rotate;
            if lossless_ok {
                let target_rot = ((primary_info.rotation - angle) % 360 + 360) % 360;
                let args = vec![
                    "-display_rotation".into(),
                    target_rot.to_string(),
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-map".into(),
                    "0".into(),
                    "-c".into(),
                    "copy".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ];
                run_ffmpeg_progress(
                    ffmpeg,
                    &args,
                    primary_info.duration,
                    stall,
                    ctrl,
                    None,
                    |p| mgr.update_progress(&job.id, p, Some("正在无损旋转")),
                )
                .await?;
            } else {
                let extra = rotate_vf(*angle, flip).join(",");
                let vf = normalize_vf(primary_info, Some(&extra));
                let mut args = vec![
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-vf".into(),
                    vf,
                ];
                append_video_codec_args(&mut args, "h264", *crf, "medium", None);
                args.extend([
                    "-c:a".into(),
                    "copy".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
                run_ffmpeg_progress(
                    ffmpeg,
                    &args,
                    primary_info.duration,
                    stall,
                    ctrl,
                    None,
                    |p| mgr.update_progress(&job.id, p, Some("正在旋转重编码")),
                )
                .await?;
            }
        }

        EditOp::Compress {
            codec,
            quality,
            resolution,
            max_fps,
            target_size_mb,
            audio_bitrate,
            preset,
            measure_quality: mq,
        } => {
            should_measure_quality = *mq;
            let mut vf_parts = Vec::new();
            let norm = normalize_vf(primary_info, None);
            if !norm.is_empty() {
                vf_parts.push(norm);
            }
            if let Some(res) = resolution {
                let short = primary_info.width.min(primary_info.height);
                if short > *res as i64 {
                    if primary_info.height > primary_info.width {
                        let w = even(*res as i64);
                        vf_parts.push(format!("scale={w}:-2"));
                    } else {
                        let h = even(*res as i64);
                        vf_parts.push(format!("scale=-2:{h}"));
                    }
                }
            }
            if let Some(mf) = max_fps
                && primary_info.fps > *mf + 0.1
            {
                vf_parts.push(format!("fps={mf}"));
            }

            let target_br_kbps = target_size_mb.map(|mb| {
                let total_bits = mb * 8.0 * 1024.0 * 1024.0 * 0.96;
                let total_kbps = total_bits / primary_info.duration.max(1.0) / 1000.0;
                let audio_k = if primary_info.has_audio {
                    *audio_bitrate as f64
                } else {
                    0.0
                };
                (total_kbps - audio_k).max(128.0) as u64
            });
            let crf = crf_for_quality(codec, quality);

            let mut args = vec!["-i".into(), primary_src.to_string_lossy().to_string()];
            if !vf_parts.is_empty() {
                args.extend(["-vf".into(), vf_parts.join(",")]);
            }
            append_video_codec_args(&mut args, codec, crf, preset, target_br_kbps);
            if primary_info.has_audio {
                args.extend([
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    format!("{audio_bitrate}k"),
                ]);
            }
            args.extend([
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在压缩视频")),
            )
            .await?;
        }

        EditOp::Mixed {
            trim,
            crop,
            rotate,
            speed,
            mute,
            compress,
        } => {
            let mut vf_parts = Vec::new();
            let norm = normalize_vf(primary_info, None);
            if !norm.is_empty() {
                vf_parts.push(norm);
            }
            if let Some(c) = crop {
                vf_parts.push(format!("crop={}:{}:{}:{}", c.width, c.height, c.x, c.y));
            }
            if let Some(r) = rotate {
                vf_parts.extend(rotate_vf(r.angle, &r.flip));
            }
            if let Some(sp) = speed {
                vf_parts.push(format!("setpts=PTS/{:.4}", sp.factor));
            }
            if let Some(res) = compress.resolution {
                let short = primary_info.width.min(primary_info.height);
                if short > res as i64 {
                    vf_parts.push(format!("scale=-2:{}", even(res as i64)));
                }
            }
            if let Some(mf) = compress.max_fps {
                vf_parts.push(format!("fps={mf}"));
            }
            let mut args = Vec::new();
            let mut est_dur = primary_info.duration;
            if let Some(seg) = trim {
                est_dur = (seg.end - seg.start).max(0.1);
                args.extend([
                    "-ss".into(),
                    format!("{:.3}", seg.start),
                    "-t".into(),
                    format!("{est_dur:.3}"),
                ]);
            }
            if let Some(sp) = speed {
                est_dur /= sp.factor;
            }
            args.extend(["-i".into(), primary_src.to_string_lossy().to_string()]);
            if !vf_parts.is_empty() {
                args.extend(["-vf".into(), vf_parts.join(",")]);
            }
            let crf = crf_for_quality(&compress.codec, &compress.quality);
            append_video_codec_args(&mut args, &compress.codec, crf, &compress.preset, None);
            if *mute || !primary_info.has_audio {
                args.push("-an".into());
            } else {
                if let Some(sp) = speed {
                    args.extend(["-af".into(), atempo_chain(sp.factor)]);
                }
                args.extend([
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    format!("{}k", compress.audio_bitrate),
                ]);
            }
            args.extend([
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(ffmpeg, &args, est_dur, stall, ctrl, None, |p| {
                mgr.update_progress(&job.id, p, Some("正在执行混合编辑"))
            })
            .await?;
        }

        EditOp::Merge {
            mode,
            width,
            height,
            fps,
            crf,
            transition,
            transition_duration,
            ..
        } => {
            let total_dur: f64 = sources.iter().map(|(_, _, i)| i.duration).sum();
            let same_format = sources.iter().all(|(_, _, i)| {
                i.video_codec == primary_info.video_codec
                    && i.width == primary_info.width
                    && i.height == primary_info.height
                    && i.has_audio == primary_info.has_audio
            });
            if (mode == "lossless" || (mode == "auto" && same_format)) && transition == "none" {
                let list_file = work_dir.join("merge.txt");
                let content: String = sources
                    .iter()
                    .map(|(_, p, _)| {
                        format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''"))
                    })
                    .collect();
                fs::write(&list_file, content).map_err(|e| FfmpegError::Io(e.to_string()))?;
                let args = vec![
                    "-f".into(),
                    "concat".into(),
                    "-safe".into(),
                    "0".into(),
                    "-i".into(),
                    list_file.to_string_lossy().to_string(),
                    "-c".into(),
                    "copy".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ];
                run_ffmpeg_progress(ffmpeg, &args, total_dur, stall, ctrl, None, |p| {
                    mgr.update_progress(&job.id, p, Some("正在无损合并"))
                })
                .await?;
            } else {
                let tw = even(
                    width
                        .map(|w| w as i64)
                        .unwrap_or(primary_info.width)
                        .max(16),
                );
                let th = even(
                    height
                        .map(|h| h as i64)
                        .unwrap_or(primary_info.height)
                        .max(16),
                );
                let tfps = fps.unwrap_or(primary_info.nominal_fps.max(24.0));
                let any_audio = sources.iter().any(|(_, _, i)| i.has_audio);
                let mut args = Vec::new();
                let mut fc = Vec::new();
                for (idx, (_, p, info)) in sources.iter().enumerate() {
                    args.extend(["-i".into(), p.to_string_lossy().to_string()]);
                    let scale = format!(
                        "scale={tw}:{th}:force_original_aspect_ratio=decrease,pad={tw}:{th}:(ow-iw)/2:(oh-ih)/2,fps={tfps:.3},setsar=1,format=yuv420p"
                    );
                    let vf = normalize_vf(info, Some(&scale));
                    fc.push(format!("[{idx}:v]{vf}[v{idx}]"));
                    if any_audio {
                        if info.has_audio {
                            fc.push(format!(
                                "[{idx}:a]aresample=48000,aformat=channel_layouts=stereo[a{idx}]"
                            ));
                        } else {
                            fc.push(format!(
                                "anullsrc=r=48000:cl=stereo:d={:.3}[a{idx}]",
                                info.duration.max(0.1)
                            ));
                        }
                    }
                }
                if transition != "none" && sources.len() >= 2 {
                    let td = transition_duration.clamp(0.05, 5.0);
                    let mut cur_v = "[v0]".to_string();
                    let mut cur_a = "[a0]".to_string();
                    let mut offset = (sources[0].2.duration - td).max(0.1);
                    for i in 1..sources.len() {
                        let out_v = if i + 1 == sources.len() {
                            "[vout]".to_string()
                        } else {
                            format!("[xv{i}]")
                        };
                        fc.push(format!("{cur_v}[v{i}]xfade=transition={transition}:duration={td:.3}:offset={offset:.3}{out_v}"));
                        cur_v = out_v;
                        if any_audio {
                            let out_a = if i + 1 == sources.len() {
                                "[aout]".to_string()
                            } else {
                                format!("[xa{i}]")
                            };
                            fc.push(format!("{cur_a}[a{i}]acrossfade=d={td:.3}{out_a}"));
                            cur_a = out_a;
                        }
                        offset += (sources[i].2.duration - td).max(0.1);
                    }
                } else {
                    let mut concat_in = String::new();
                    for i in 0..sources.len() {
                        concat_in.push_str(&format!("[v{i}]"));
                        if any_audio {
                            concat_in.push_str(&format!("[a{i}]"));
                        }
                    }
                    let a_n = if any_audio { 1 } else { 0 };
                    let out_l = if any_audio { "[vout][aout]" } else { "[vout]" };
                    fc.push(format!(
                        "{concat_in}concat=n={}:v=1:a={a_n}{out_l}",
                        sources.len()
                    ));
                }
                args.extend([
                    "-filter_complex".into(),
                    fc.join(";"),
                    "-map".into(),
                    "[vout]".into(),
                ]);
                if any_audio {
                    args.extend(["-map".into(), "[aout]".into()]);
                }
                append_video_codec_args(&mut args, "h264", *crf, "medium", None);
                if any_audio {
                    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "160k".into()]);
                }
                args.extend([
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
                run_ffmpeg_progress(ffmpeg, &args, total_dur, stall, ctrl, None, |p| {
                    mgr.update_progress(&job.id, p, Some("正在合并视频"))
                })
                .await?;
            }
        }

        EditOp::Crop {
            x,
            y,
            width,
            height,
            crf,
        } => {
            let extra = format!("crop={width}:{height}:{x}:{y}");
            let vf = normalize_vf(primary_info, Some(&extra));
            let mut args = vec![
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-vf".into(),
                vf,
            ];
            append_video_codec_args(&mut args, "h264", *crf, "medium", None);
            args.extend([
                "-c:a".into(),
                "copy".into(),
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在裁切画面")),
            )
            .await?;
        }

        EditOp::Speed { factor, crf } => {
            let vf = normalize_vf(primary_info, Some(&format!("setpts=PTS/{factor:.4}")));
            let mut args = vec![
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-vf".into(),
                vf,
            ];
            append_video_codec_args(&mut args, "h264", *crf, "medium", None);
            if primary_info.has_audio {
                args.extend([
                    "-af".into(),
                    atempo_chain(*factor),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "160k".into(),
                ]);
            }
            args.extend([
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration / factor,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在变速处理")),
            )
            .await?;
        }

        EditOp::Mute {} => {
            let args = vec![
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-c:v".into(),
                "copy".into(),
                "-an".into(),
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ];
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在移除音轨")),
            )
            .await?;
        }

        EditOp::Convert { format } => {
            let mut args = vec!["-i".into(), primary_src.to_string_lossy().to_string()];
            match format.as_str() {
                "webm" => {
                    let vf = normalize_vf(primary_info, None);
                    if !vf.is_empty() {
                        args.extend(["-vf".into(), vf]);
                    }
                    args.extend([
                        "-c:v".into(),
                        "libvpx-vp9".into(),
                        "-crf".into(),
                        "30".into(),
                        "-b:v".into(),
                        "0".into(),
                        "-c:a".into(),
                        "libopus".into(),
                        "-b:a".into(),
                        "128k".into(),
                    ]);
                }
                "mkv" => {
                    args.extend(["-c".into(), "copy".into()]);
                }
                _ => {
                    if matches!(primary_info.video_codec.as_str(), "h264" | "hevc" | "av1") {
                        args.extend(["-c:v".into(), "copy".into()]);
                    } else {
                        append_video_codec_args(&mut args, "h264", 20, "medium", None);
                    }
                    args.extend([
                        "-c:a".into(),
                        "aac".into(),
                        "-b:a".into(),
                        "160k".into(),
                        "-movflags".into(),
                        "+faststart".into(),
                    ]);
                }
            }
            args.push(out_path.to_string_lossy().to_string());
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在转换格式")),
            )
            .await?;
        }

        EditOp::ExtractAudio { format } => {
            let mut args = vec![
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-vn".into(),
            ];
            if format == "m4a" {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            } else {
                args.extend([
                    "-c:a".into(),
                    "libmp3lame".into(),
                    "-q:a".into(),
                    "2".into(),
                ]);
            }
            args.push(out_path.to_string_lossy().to_string());
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在提取音频")),
            )
            .await?;
        }

        EditOp::EmbedCover {} => {
            let poster = settings
                .derived_dir()
                .join(&primary_video.id)
                .join("poster.jpg");
            if !poster.is_file() {
                return Err(FfmpegError::Io("请先为视频设置封面".into()));
            }
            let args = vec![
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-i".into(),
                poster.to_string_lossy().to_string(),
                "-map".into(),
                "0".into(),
                "-map".into(),
                "1".into(),
                "-c".into(),
                "copy".into(),
                "-disposition:v:1".into(),
                "attached_pic".into(),
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ];
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在写入封面")),
            )
            .await?;
        }

        EditOp::Audio {
            mode,
            gain_db,
            music_gain_db,
            normalize,
            target_lufs,
            denoise,
            fade_in,
            fade_out,
            audio_asset_id,
            loop_audio,
            loop_flag,
            offset,
        } => {
            let should_loop = *loop_audio || *loop_flag;
            let mut chain = Vec::new();
            if *denoise > 0.0 && mode != "replace" {
                chain.push(format!("afftdn=nr={denoise:.1}"));
            }
            if gain_db.abs() > 0.01 && mode != "replace" {
                chain.push(format!("volume={gain_db:.1}dB"));
            }
            if *normalize {
                chain.push(format!("loudnorm=I={target_lufs:.1}:TP=-1.5:LRA=11"));
            }
            if *fade_in > 0.0 {
                chain.push(format!("afade=t=in:st=0:d={fade_in:.2}"));
            }
            if *fade_out > 0.0 && primary_info.duration > *fade_out {
                chain.push(format!(
                    "afade=t=out:st={:.2}:d={fade_out:.2}",
                    primary_info.duration - fade_out
                ));
            }
            let mut args = vec!["-i".into(), primary_src.to_string_lossy().to_string()];
            if mode == "adjust" {
                let af = if chain.is_empty() {
                    "anull".into()
                } else {
                    chain.join(",")
                };
                args.extend([
                    "-c:v".into(),
                    "copy".into(),
                    "-af".into(),
                    af,
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "192k".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
            } else {
                let aid = audio_asset_id
                    .as_deref()
                    .ok_or_else(|| FfmpegError::Io("缺少外部音频素材".into()))?;
                let apath = asset_path(mgr, settings, aid)?;
                if should_loop {
                    args.extend(["-stream_loop".into(), "-1".into()]);
                }
                if *offset > 0.0 {
                    args.extend(["-ss".into(), format!("{offset:.3}")]);
                }
                args.extend(["-i".into(), apath.to_string_lossy().to_string()]);
                let fc = if mode == "replace" {
                    let mut mchain = vec![format!("volume={music_gain_db:.1}dB")];
                    mchain.extend(chain);
                    format!("[1:a]{}[aout]", mchain.join(","))
                } else {
                    let orig_f = if chain.is_empty() {
                        "anull".into()
                    } else {
                        chain.join(",")
                    };
                    format!(
                        "[0:a]{orig_f}[orig];[1:a]volume={music_gain_db:.1}dB[bgm];[orig][bgm]amix=inputs=2:duration=first[aout]"
                    )
                };
                args.extend([
                    "-filter_complex".into(),
                    fc,
                    "-map".into(),
                    "0:v:0".into(),
                    "-map".into(),
                    "[aout]".into(),
                    "-c:v".into(),
                    "copy".into(),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "192k".into(),
                    "-shortest".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
            }
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在处理音频")),
            )
            .await?;
        }

        EditOp::Watermark {
            mode,
            image_asset_id,
            text,
            position,
            x,
            y,
            margin_percent,
            opacity,
            width_percent,
            font_size,
            color,
            border_width,
            box_bg,
            box_flag,
            crf,
        } => {
            if mode == "image" {
                let iid = image_asset_id
                    .as_deref()
                    .ok_or_else(|| FfmpegError::Io("缺少水印图片".into()))?;
                let ipath = asset_path(mgr, settings, iid)?;
                let target_w =
                    even(((primary_info.width as f64) * (*width_percent / 100.0)).round() as i64);
                let (ox, oy) = position_expr(position, *x, *y, *margin_percent, false);
                let base_vf = normalize_vf(primary_info, None);
                let base_chain = if base_vf.is_empty() {
                    "null".into()
                } else {
                    base_vf
                };
                let fc = format!(
                    "[0:v]{base_chain}[base];[1:v]scale={target_w}:-1,format=rgba,colorchannelmixer=aa={opacity:.3}[wm];[base][wm]overlay={ox}:{oy}[vout]"
                );
                let mut args = vec![
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-i".into(),
                    ipath.to_string_lossy().to_string(),
                    "-filter_complex".into(),
                    fc,
                    "-map".into(),
                    "[vout]".into(),
                    "-map".into(),
                    "0:a?".into(),
                ];
                append_video_codec_args(&mut args, "h264", *crf, "medium", None);
                args.extend([
                    "-c:a".into(),
                    "copy".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
                run_ffmpeg_progress(
                    ffmpeg,
                    &args,
                    primary_info.duration,
                    stall,
                    ctrl,
                    None,
                    |p| mgr.update_progress(&job.id, p, Some("正在添加图片水印")),
                )
                .await?;
            } else {
                let text_file = work_dir.join("wm.txt");
                fs::write(&text_file, text).map_err(|e| FfmpegError::Io(e.to_string()))?;
                let (tx, ty) = position_expr(position, *x, *y, *margin_percent, true);
                let font_opt = settings
                    .resolve_font_path()
                    .map(|p| format!("fontfile='{}':", p.to_string_lossy().replace(':', "\\:")))
                    .unwrap_or_default();
                let show_box = *box_bg || *box_flag;
                let box_opt = if show_box {
                    ":box=1:boxcolor=black@0.45:boxborderw=8"
                } else {
                    ""
                };
                let dt = format!(
                    "drawtext={font_opt}textfile='{}':fontsize={font_size}:fontcolor={color}@{opacity:.3}:borderw={border_width}:bordercolor=black@{opacity:.3}{box_opt}:x={tx}:y={ty}",
                    text_file.to_string_lossy().replace(':', "\\:")
                );
                let vf = normalize_vf(primary_info, Some(&dt));
                let mut args = vec![
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-vf".into(),
                    vf,
                ];
                append_video_codec_args(&mut args, "h264", *crf, "medium", None);
                args.extend([
                    "-c:a".into(),
                    "copy".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                    out_path.to_string_lossy().to_string(),
                ]);
                run_ffmpeg_progress(
                    ffmpeg,
                    &args,
                    primary_info.duration,
                    stall,
                    ctrl,
                    None,
                    |p| mgr.update_progress(&job.id, p, Some("正在添加文字水印")),
                )
                .await?;
            }
        }

        EditOp::Animation {
            format,
            start,
            end,
            fps,
            width,
            loop_anim,
            colors,
            dither,
            quality,
            lossless,
        } => {
            let dur = (end - start).max(0.1);
            let w = even(*width as i64);
            let base = format!("fps={fps},scale={w}:-2:flags=lanczos");
            let vf = normalize_vf(primary_info, Some(&base));
            if format == "webp" {
                let args = vec![
                    "-ss".into(),
                    format!("{start:.3}"),
                    "-t".into(),
                    format!("{dur:.3}"),
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-vf".into(),
                    vf,
                    "-an".into(),
                    "-c:v".into(),
                    "libwebp_anim".into(),
                    "-lossless".into(),
                    if *lossless { "1" } else { "0" }.into(),
                    "-q:v".into(),
                    quality.to_string(),
                    "-loop".into(),
                    if *loop_anim { "0" } else { "1" }.into(),
                    out_path.to_string_lossy().to_string(),
                ];
                run_ffmpeg_progress(ffmpeg, &args, dur, stall, ctrl, None, |p| {
                    mgr.update_progress(&job.id, p, Some("正在导出 WebP 动图"))
                })
                .await?;
            } else {
                let fc = format!(
                    "[0:v]{vf},split[s0][s1];[s0]palettegen=max_colors={colors}[p];[s1][p]paletteuse=dither={dither}"
                );
                let args = vec![
                    "-ss".into(),
                    format!("{start:.3}"),
                    "-t".into(),
                    format!("{dur:.3}"),
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-filter_complex".into(),
                    fc,
                    "-an".into(),
                    "-loop".into(),
                    if *loop_anim { "0" } else { "-1" }.into(),
                    out_path.to_string_lossy().to_string(),
                ];
                run_ffmpeg_progress(ffmpeg, &args, dur, stall, ctrl, None, |p| {
                    mgr.update_progress(&job.id, p, Some("正在导出 GIF 动图"))
                })
                .await?;
            }
        }

        EditOp::Adjust {
            brightness,
            contrast,
            saturation,
            lut_asset_id,
            denoise,
            stabilize,
            shakiness,
            accuracy,
            smoothing,
            zoom,
            autozoom,
            crf,
        } => {
            let mut parts = Vec::new();
            let norm = normalize_vf(primary_info, None);
            if !norm.is_empty() {
                parts.push(norm);
            }
            if *stabilize {
                let trf = work_dir.join("transforms.trf");
                let det_args = vec![
                    "-i".into(),
                    primary_src.to_string_lossy().to_string(),
                    "-vf".into(),
                    format!(
                        "vidstabdetect=shakiness={shakiness}:accuracy={accuracy}:result='{}'",
                        trf.to_string_lossy()
                    ),
                    "-f".into(),
                    "null".into(),
                    "-".into(),
                ];
                run_ffmpeg_progress(
                    ffmpeg,
                    &det_args,
                    primary_info.duration,
                    stall,
                    ctrl,
                    None,
                    |p| mgr.update_progress(&job.id, p * 0.5, Some("防抖分析中")),
                )
                .await?;
                let optzoom = if *autozoom { 1 } else { 0 };
                parts.push(format!(
                    "vidstabtransform=input='{}':smoothing={smoothing}:zoom={zoom:.1}:optzoom={optzoom}",
                    trf.to_string_lossy()
                ));
            }
            if brightness.abs() > 0.001
                || (contrast - 1.0).abs() > 0.001
                || (saturation - 1.0).abs() > 0.001
            {
                parts.push(format!("eq=brightness={brightness:.3}:contrast={contrast:.3}:saturation={saturation:.3}"));
            }
            if *denoise > 0.0 {
                parts.push(format!("hqdn3d={denoise:.2}"));
            }
            if let Some(lid) = lut_asset_id {
                let lpath = asset_path(mgr, settings, lid)?;
                parts.push(format!(
                    "lut3d=file='{}'",
                    lpath.to_string_lossy().replace(':', "\\:")
                ));
            }
            let mut args = vec!["-i".into(), primary_src.to_string_lossy().to_string()];
            if !parts.is_empty() {
                args.extend(["-vf".into(), parts.join(",")]);
            }
            append_video_codec_args(&mut args, "h264", *crf, "medium", None);
            args.extend([
                "-c:a".into(),
                "copy".into(),
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| {
                    mgr.update_progress(
                        &job.id,
                        if *stabilize { 0.5 + p * 0.5 } else { p },
                        Some("正在调整画面"),
                    )
                },
            )
            .await?;
        }

        EditOp::Effect {
            mode,
            start,
            end,
            duration,
            factor,
            crf,
        } => {
            let seg_end = end
                .unwrap_or(primary_info.duration)
                .min(primary_info.duration);
            let mut args = vec!["-i".into(), primary_src.to_string_lossy().to_string()];
            let norm = normalize_vf(primary_info, None);
            let vp = if norm.is_empty() {
                String::new()
            } else {
                format!("{norm},")
            };
            match mode.as_str() {
                "reverse" => {
                    let fc = if primary_info.has_audio {
                        format!(
                            "[0:v]{vp}trim=start={start:.3}:end={seg_end:.3},setpts=PTS-STARTPTS,reverse[vout];[0:a]atrim=start={start:.3}:end={seg_end:.3},asetpts=PTS-STARTPTS,areverse[aout]"
                        )
                    } else {
                        format!(
                            "[0:v]{vp}trim=start={start:.3}:end={seg_end:.3},setpts=PTS-STARTPTS,reverse[vout]"
                        )
                    };
                    args.extend(["-filter_complex".into(), fc, "-map".into(), "[vout]".into()]);
                    if primary_info.has_audio {
                        args.extend(["-map".into(), "[aout]".into()]);
                    }
                }
                "freeze" => {
                    let fc = format!(
                        "[0:v]{vp}trim=start={start:.3},setpts=PTS-STARTPTS,tpad=start_duration={duration:.3}:start_mode=clone[vout]"
                    );
                    args.extend([
                        "-filter_complex".into(),
                        fc,
                        "-map".into(),
                        "[vout]".into(),
                        "-an".into(),
                    ]);
                }
                _ => {
                    // slow motion on selected range
                    let fc = if primary_info.has_audio {
                        format!(
                            "[0:v]{vp}trim=start={start:.3}:end={seg_end:.3},setpts=(PTS-STARTPTS)/{factor:.4}[vout];[0:a]atrim=start={start:.3}:end={seg_end:.3},asetpts=PTS-STARTPTS,{}[aout]",
                            atempo_chain(*factor)
                        )
                    } else {
                        format!(
                            "[0:v]{vp}trim=start={start:.3}:end={seg_end:.3},setpts=(PTS-STARTPTS)/{factor:.4}[vout]"
                        )
                    };
                    args.extend(["-filter_complex".into(), fc, "-map".into(), "[vout]".into()]);
                    if primary_info.has_audio {
                        args.extend(["-map".into(), "[aout]".into()]);
                    }
                }
            }
            append_video_codec_args(&mut args, "h264", *crf, "medium", None);
            if primary_info.has_audio && mode != "freeze" {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "160k".into()]);
            }
            args.extend([
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在生成片段效果")),
            )
            .await?;
        }

        EditOp::Composite {
            layout,
            width,
            height,
            fps,
            audio_mode,
            audio_source,
            pip_scale,
            pip_x,
            pip_y,
            pip_opacity,
            crf,
            ..
        } => {
            let mut args = Vec::new();
            for (_, p, _) in sources {
                args.extend(["-i".into(), p.to_string_lossy().to_string()]);
            }
            let mut fc = Vec::new();
            if layout == "pip" && sources.len() >= 2 {
                let pw = even(((*width as f64) * (*pip_scale / 100.0)).round() as i64);
                let ox = format!("(W-w)*{:.4}", pip_x / 100.0);
                let oy = format!("(H-h)*{:.4}", pip_y / 100.0);
                fc.push(format!("[0:v]scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,fps={fps:.3}[bg]"));
                fc.push(format!("[1:v]scale={pw}:-2,format=rgba,colorchannelmixer=aa={pip_opacity:.3},fps={fps:.3}[fg]"));
                fc.push(format!("[bg][fg]overlay={ox}:{oy}:shortest=1[vout]"));
            } else {
                let n = sources.len();
                let cell_w = if layout == "vertical" {
                    *width as i64
                } else {
                    even((*width as i64) / n.min(2) as i64)
                };
                let cell_h = if layout == "horizontal" {
                    *height as i64
                } else {
                    even((*height as i64) / n.div_ceil(2) as i64)
                };
                let mut stack_in = String::new();
                for i in 0..n {
                    fc.push(format!("[{i}:v]scale={cell_w}:{cell_h}:force_original_aspect_ratio=decrease,pad={cell_w}:{cell_h}:(ow-iw)/2:(oh-ih)/2,fps={fps:.3}[v{i}]"));
                    stack_in.push_str(&format!("[v{i}]"));
                }
                let stack_f = match layout.as_str() {
                    "vertical" => format!("{stack_in}vstack=inputs={n}[vout]"),
                    "horizontal" => format!("{stack_in}hstack=inputs={n}[vout]"),
                    _ => format!("{stack_in}xstack=inputs={n}:layout=0_0|w0_0|0_h0|w0_h0[vout]"),
                };
                fc.push(stack_f);
            }
            args.extend([
                "-filter_complex".into(),
                fc.join(";"),
                "-map".into(),
                "[vout]".into(),
            ]);
            if audio_mode == "source"
                && sources
                    .get(*audio_source)
                    .is_some_and(|(_, _, i)| i.has_audio)
            {
                args.extend([
                    "-map".into(),
                    format!("{audio_source}:a"),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "160k".into(),
                ]);
            } else {
                args.push("-an".into());
            }
            append_video_codec_args(&mut args, "h264", *crf, "medium", None);
            args.extend([
                "-movflags".into(),
                "+faststart".into(),
                out_path.to_string_lossy().to_string(),
            ]);
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在画中画/分屏合成")),
            )
            .await?;
        }

        EditOp::Repair {} => {
            let args = vec![
                "-err_detect".into(),
                "ignore_err".into(),
                "-fflags".into(),
                "+genpts+discardcorrupt".into(),
                "-i".into(),
                primary_src.to_string_lossy().to_string(),
                "-map".into(),
                "0:v:0".into(),
                "-map".into(),
                "0:a?".into(),
                "-c".into(),
                "copy".into(),
                out_path.to_string_lossy().to_string(),
            ];
            run_ffmpeg_progress(
                ffmpeg,
                &args,
                primary_info.duration,
                stall,
                ctrl,
                None,
                |p| mgr.update_progress(&job.id, p, Some("正在修复重新封装")),
            )
            .await?;
        }
    }

    mgr.update_progress(&job.id, 0.92, Some("正在校验输出文件"));
    let probed =
        validate_output_media(&settings.ffprobe, &out_path, edit.is_download_only()).await?;

    if should_measure_quality && !edit.is_download_only() {
        let has_vmaf = mgr
            .capabilities
            .read()
            .expect("caps lock")
            .filters
            .contains("libvmaf");
        if let Some(q) = measure_quality(ffmpeg, primary_src, &out_path, has_vmaf).await {
            let mut p = job.params.clone();
            if let Some(obj) = p.as_object_mut() {
                obj.insert("quality".into(), q);
            }
            let _ = mgr.db.write(|conn| {
                conn.execute(
                    "UPDATE jobs SET params = ?1 WHERE id = ?2",
                    params![p.to_string(), job.id],
                )?;
                Ok(())
            });
        }
    }

    if edit.is_download_only() {
        let export_name = format!("{}-{}.{out_ext}", primary_video.title, edit.op_name());
        let target = settings.exports_dir().join(format!("{}.{out_ext}", job.id));
        if fs::rename(&out_path, &target).is_err() {
            fs::copy(&out_path, &target).map_err(|e| FfmpegError::Io(e.to_string()))?;
        }
        let rel = format!("exports/{}.{out_ext}", job.id);
        let mut p = job.params.clone();
        if let Some(obj) = p.as_object_mut() {
            obj.insert("name".into(), json!(export_name));
        }
        mgr.db
            .write(|conn| {
                conn.execute(
                    "UPDATE jobs SET result_file = ?1, params = ?2 WHERE id = ?3",
                    params![rel, p.to_string(), job.id],
                )?;
                Ok(())
            })
            .map_err(|e| FfmpegError::Io(e.to_string()))?;
        return Ok(());
    }

    // Store as new video or replace original (moving old original into trash).
    let out_info = probed.ok_or_else(|| FfmpegError::Io("无法探测输出视频".into()))?;
    let storage_id = output_opts
        .storage_id
        .clone()
        .unwrap_or_else(|| settings.storage_default.clone());
    let lib_dir =
        library_root(settings, &storage_id).map_err(|e| FfmpegError::Io(format!("{e:?}")))?;
    let new_vid = Uuid::new_v4().simple().to_string();
    let dest = lib_dir.join(format!("{new_vid}.{out_ext}"));
    if fs::rename(&out_path, &dest).is_err() {
        fs::copy(&out_path, &dest).map_err(|e| FfmpegError::Io(e.to_string()))?;
    }
    let out_size = fs::metadata(&dest).map(|m| m.len() as i64).unwrap_or(0);
    let encoded_path = encode_path(settings, &dest, &storage_id);
    let now = format_sqlite_dt(Utc::now());

    let edit_sources: Vec<Value> = sources
        .iter()
        .map(|(v, _, _)| json!({ "id": v.id, "title": v.title, "file_path": v.file_path, "size": v.size }))
        .collect();
    let edit_json = serde_json::to_string(edit).unwrap_or_else(|_| "{}".into());
    let sources_json = Value::Array(edit_sources).to_string();
    let mut out_meta = out_info.to_meta();
    let poster_ver = Utc::now().timestamp();

    let result_vid = if output_opts.mode == "replace" {
        let backup_id = Uuid::new_v4().simple().to_string();
        let old_poster = settings
            .derived_dir()
            .join(&primary_video.id)
            .join("poster.jpg");
        let backup_derived = settings.derived_dir().join(&backup_id);
        let backup_has_poster = if old_poster.is_file() {
            fs::create_dir_all(&backup_derived).is_ok()
                && fs::copy(&old_poster, backup_derived.join("poster.jpg")).is_ok()
        } else {
            false
        };

        let custom_cover = primary_video
            .meta
            .get("custom_cover")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let (has_poster, next_cover_time) = if custom_cover && old_poster.is_file() {
            out_meta.insert("custom_cover".into(), json!(true));
            if let Some(pv) = primary_video.meta.get("poster_version") {
                out_meta.insert("poster_version".into(), pv.clone());
            }
            (true, None)
        } else {
            let preserved_time = primary_video
                .cover_time
                .filter(|&t| t >= 0.0 && (out_info.duration <= 0.0 || t < out_info.duration));
            let target_time = preserved_time
                .unwrap_or_else(|| crate::media::derive::default_cover_time(&out_info));
            match crate::media::derive::make_poster(
                ffmpeg,
                &dest,
                target_time,
                &old_poster,
                &out_info,
            )
            .await
            {
                Ok(actual_time) => {
                    out_meta.insert("poster_version".into(), json!(poster_ver));
                    if preserved_time.is_none() {
                        out_meta.insert("auto_cover_time".into(), json!(actual_time));
                    }
                    (true, preserved_time)
                }
                Err(_) => {
                    let _ = fs::remove_file(&old_poster);
                    (false, None)
                }
            }
        };
        let meta_json = Value::Object(out_meta).to_string();

        mgr.db
            .write(|conn| {
                let tx = conn.transaction()?;
                // Save replaced original into trash so the user can still recover it.
                tx.execute(
                    "INSERT INTO videos (id, title, description, original_name, file_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, audio_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at, deleted_at, rating, favorite, captured_at, source_video_id, edit_params, edit_sources, edited_at)
                     SELECT ?1, title, description, original_name, file_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, audio_codec, meta, ?2, 0, 0, asset_version, created_at, updated_at, ?3, rating, favorite, captured_at, source_video_id, edit_params, edit_sources, edited_at
                     FROM videos WHERE id = ?4",
                    params![backup_id, backup_has_poster, now, primary_video.id],
                )?;
                tx.execute(
                    "UPDATE videos SET file_path=?1, playable_path=NULL, size=?2, duration=?3, width=?4, height=?5, fps=?6, bitrate=?7, container=?8, video_codec=?9, audio_codec=?10, meta=?11, has_poster=?12, cover_time=?13, status='ready', asset_version=asset_version+1, source_video_id=?14, edit_params=?15, edit_sources=?16, edited_at=?17, updated_at=?17 WHERE id=?18",
                    params![
                        encoded_path, out_size, out_info.duration, out_info.width, out_info.height,
                        out_info.fps, out_info.bitrate, out_info.container, out_info.video_codec,
                        out_info.audio_codec, meta_json, has_poster, next_cover_time, backup_id,
                        edit_json, sources_json, now, primary_video.id,
                    ],
                )?;
                tx.execute("UPDATE jobs SET result_video_id = ?1 WHERE id = ?2", params![primary_video.id, job.id])?;
                tx.commit()?;
                Ok(())
            })
            .map_err(|e| FfmpegError::Io(e.to_string()))?;
        primary_video.id.clone()
    } else {
        let new_poster = settings.derived_dir().join(&new_vid).join("poster.jpg");
        let target_time = crate::media::derive::default_cover_time(&out_info);
        let has_poster = match crate::media::derive::make_poster(
            ffmpeg,
            &dest,
            target_time,
            &new_poster,
            &out_info,
        )
        .await
        {
            Ok(actual_time) => {
                out_meta.insert("poster_version".into(), json!(poster_ver));
                out_meta.insert("auto_cover_time".into(), json!(actual_time));
                true
            }
            Err(_) => false,
        };
        let meta_json = Value::Object(out_meta).to_string();

        let title = output_opts
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} ({})", primary_video.title, edit.op_name()));
        let orig_name = format!("{title}.{out_ext}");
        mgr.db
            .write(|conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO videos (id, title, description, original_name, file_path, folder_id, status, size, duration, width, height, fps, bitrate, container, video_codec, audio_codec, meta, has_poster, has_preview, has_sprite, asset_version, created_at, updated_at, rating, favorite, captured_at, source_video_id, edit_params, edit_sources, edited_at, metadata_overrides, custom_fields)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ready', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 0, 0, 1, ?18, ?18, 0, 0, ?19, ?20, ?21, ?22, ?18, ?23, ?24)",
                    params![
                        new_vid, title, primary_video.description, orig_name, encoded_path,
                        primary_video.folder_id, out_size, out_info.duration, out_info.width,
                        out_info.height, out_info.fps, out_info.bitrate, out_info.container,
                        out_info.video_codec, out_info.audio_codec, meta_json, has_poster, now,
                        primary_video.captured_at, primary_video.id, edit_json, sources_json,
                        Value::Object(primary_video.metadata_overrides.clone()).to_string(),
                        primary_video.custom_fields.to_string(),
                    ],
                )?;
                tx.execute("UPDATE jobs SET result_video_id = ?1 WHERE id = ?2", params![new_vid, job.id])?;
                tx.commit()?;
                Ok(())
            })
            .map_err(|e| FfmpegError::Io(e.to_string()))?;
        new_vid
    };

    // Enqueue low-priority sprite/preview refresh for the newly created/replaced video.
    let _ = mgr.submit("sprite", json!({}), vec![result_vid], 0, "生成缩略图");
    Ok(())
}
