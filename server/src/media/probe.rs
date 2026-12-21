//! FFprobe metadata extractor: dimensions, rotation, HDR/Dolby Vision, VFR, audio, tags, chapters.

use serde_json::{Map, Value, json};
use std::path::Path;

use crate::media::ffmpeg::{FfmpegError, run_ffprobe_json};

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub duration: f64,
    pub width: i64,
    pub height: i64,
    pub coded_width: i64,
    pub coded_height: i64,
    pub rotation: i64,
    pub fps: f64,
    pub nominal_fps: f64,
    pub variable_frame_rate: bool,
    pub bitrate: i64,
    pub container: String,
    pub video_codec: String,
    pub video_profile: Option<String>,
    pub video_level: Option<i64>,
    pub video_bitrate: Option<i64>,
    pub pix_fmt: Option<String>,
    pub color_transfer: Option<String>,
    pub dolby_vision_profile: Option<i64>,
    pub field_order: Option<String>,
    pub audio_codec: Option<String>,
    pub sample_rate: Option<i64>,
    pub channels: Option<i64>,
    pub channel_layout: Option<String>,
    pub audio_bitrate: Option<i64>,
    pub has_audio: bool,
    pub format_tags: Map<String, Value>,
    pub chapters: Vec<Value>,
}

impl MediaInfo {
    pub fn is_hdr(&self) -> bool {
        matches!(
            self.color_transfer.as_deref(),
            Some("smpte2084" | "arib-std-b67")
        ) || self.dolby_vision_profile.is_some()
    }

    pub fn is_interlaced(&self) -> bool {
        matches!(self.field_order.as_deref(), Some("tt" | "bb" | "tb" | "bt"))
    }

    pub fn is_browser_playable(&self) -> bool {
        let ok_container = matches!(self.container.as_str(), "mp4" | "mov" | "webm");
        let ok_video = matches!(self.video_codec.as_str(), "h264" | "vp8" | "vp9" | "av1");
        let ok_audio = self
            .audio_codec
            .as_deref()
            .is_none_or(|a| matches!(a, "aac" | "mp3" | "opus" | "vorbis" | "flac"));
        let ok_8bit = self
            .pix_fmt
            .as_deref()
            .is_none_or(|p| !p.contains("10") && !p.contains("12"));
        ok_container && ok_video && ok_audio && ok_8bit && !self.is_hdr() && !self.is_interlaced()
    }

    pub fn to_meta(&self) -> Map<String, Value> {
        let mut meta = self.format_tags.clone();
        meta.insert("rotation".into(), json!(self.rotation));
        meta.insert("coded_width".into(), json!(self.coded_width));
        meta.insert("coded_height".into(), json!(self.coded_height));
        meta.insert("video_profile".into(), json!(self.video_profile));
        if let Some(v) = self.video_level {
            meta.insert("video_level".into(), json!(v));
        }
        if let Some(v) = self.video_bitrate {
            meta.insert("video_bitrate".into(), json!(v));
        }
        if let Some(ref v) = self.pix_fmt {
            meta.insert("pix_fmt".into(), json!(v));
        }
        if let Some(ref v) = self.color_transfer {
            meta.insert("color_transfer".into(), json!(v));
        }
        if let Some(v) = self.dolby_vision_profile {
            meta.insert("dolby_vision_profile".into(), json!(v));
        }
        if let Some(ref v) = self.field_order {
            meta.insert("field_order".into(), json!(v));
        }
        if self.variable_frame_rate {
            meta.insert("variable_frame_rate".into(), json!(true));
            meta.insert("nominal_fps".into(), json!(self.nominal_fps));
        }
        if let Some(v) = self.sample_rate {
            meta.insert("sample_rate".into(), json!(v));
        }
        if let Some(v) = self.channels {
            meta.insert("channels".into(), json!(v));
        }
        if let Some(ref v) = self.channel_layout {
            meta.insert("channel_layout".into(), json!(v));
        }
        if let Some(v) = self.audio_bitrate {
            meta.insert("audio_bitrate".into(), json!(v));
        }
        meta.insert("chapters".into(), Value::Array(self.chapters.clone()));
        meta
    }
}

fn parse_rate(raw: Option<&str>) -> f64 {
    let Some(s) = raw else { return 0.0 };
    if let Some((num, den)) = s.split_once('/') {
        let n: f64 = num.parse().unwrap_or(0.0);
        let d: f64 = den.parse().unwrap_or(0.0);
        if d > 0.0 && n > 0.0 {
            return (n / d * 1000.0).round() / 1000.0;
        }
    }
    s.parse::<f64>().unwrap_or(0.0)
}

fn parse_num_f64(val: Option<&Value>) -> f64 {
    val.and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
    .filter(|x| x.is_finite())
    .unwrap_or(0.0)
}

fn parse_num_i64(val: Option<&Value>) -> Option<i64> {
    val.and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn parse_rotation(stream: &Value) -> i64 {
    if let Some(side) = stream.get("side_data_list").and_then(|v| v.as_array()) {
        for item in side {
            if let Some(rot) = parse_num_i64(item.get("rotation")) {
                return ((rot % 360) + 360) % 360;
            }
        }
    }
    if let Some(rot) = parse_num_i64(stream.get("tags").and_then(|t| t.get("rotate"))) {
        return ((rot % 360) + 360) % 360;
    }
    0
}

fn parse_dovi_profile(stream: &Value) -> Option<i64> {
    let side = stream.get("side_data_list")?.as_array()?;
    for item in side {
        if item
            .get("side_data_type")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.contains("DOVI"))
        {
            return parse_num_i64(item.get("dv_profile"));
        }
    }
    None
}

fn normalize_container(format_name: &str, path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "ts" | "flv"
    ) {
        return if ext == "m4v" { "mp4".into() } else { ext };
    }
    let first = format_name.split(',').next().unwrap_or("");
    match first {
        "matroska" => "mkv".into(),
        "mov" => "mp4".into(),
        "mpegts" => "ts".into(),
        other => other.to_string(),
    }
}

pub async fn probe_file(ffprobe: &str, path: &Path) -> Result<MediaInfo, FfmpegError> {
    let args = vec![
        "-v".into(),
        "error".into(),
        "-print_format".into(),
        "json".into(),
        "-show_format".into(),
        "-show_streams".into(),
        "-show_chapters".into(),
        path.to_string_lossy().to_string(),
    ];
    let data = run_ffprobe_json(ffprobe, &args, 60).await?;
    let format = data.get("format").cloned().unwrap_or(Value::Null);
    let streams = data
        .get("streams")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let vstream = streams
        .iter()
        .find(|s| {
            s.get("codec_type").and_then(|v| v.as_str()) == Some("video")
                && s.get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(|v| v.as_i64())
                    != Some(1)
        })
        .ok_or_else(|| FfmpegError::Io("文件中没有视频轨道".into()))?;
    let astream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"));

    let duration =
        parse_num_f64(format.get("duration")).max(parse_num_f64(vstream.get("duration")));
    let coded_width = parse_num_i64(vstream.get("width")).unwrap_or(0);
    let coded_height = parse_num_i64(vstream.get("height")).unwrap_or(0);
    let rotation = parse_rotation(vstream);
    let (width, height) = if rotation == 90 || rotation == 270 {
        (coded_height, coded_width)
    } else {
        (coded_width, coded_height)
    };

    let avg_fps = parse_rate(vstream.get("avg_frame_rate").and_then(|v| v.as_str()));
    let r_fps = parse_rate(vstream.get("r_frame_rate").and_then(|v| v.as_str()));
    let fps = if avg_fps > 0.0 { avg_fps } else { r_fps };
    let nominal_fps = if r_fps > 0.0 && r_fps <= 240.0 {
        r_fps
    } else {
        fps
    };
    let vfr = avg_fps > 0.0
        && r_fps > 0.0
        && r_fps <= 240.0
        && ((r_fps - avg_fps).abs() / r_fps.max(1.0) > 0.05);

    let bitrate = parse_num_i64(format.get("bit_rate")).unwrap_or(0);
    let container = normalize_container(
        format
            .get("format_name")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        path,
    );
    let video_codec = vstream
        .get("codec_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut format_tags = format
        .get("tags")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if let Some(stags) = vstream.get("tags").and_then(|v| v.as_object()) {
        for (k, v) in stags {
            format_tags.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    let chapters = data
        .get("chapters")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let start = parse_num_f64(c.get("start_time"));
                    let end = parse_num_f64(c.get("end_time"));
                    let title = c
                        .get("tags")
                        .and_then(|t| t.get("title"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("章节");
                    if end > start {
                        Some(json!({ "start": start, "end": end, "title": title }))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(MediaInfo {
        duration,
        width,
        height,
        coded_width,
        coded_height,
        rotation,
        fps,
        nominal_fps,
        variable_frame_rate: vfr,
        bitrate,
        container,
        video_codec,
        video_profile: vstream
            .get("profile")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        video_level: parse_num_i64(vstream.get("level")).filter(|&l| l > 0),
        video_bitrate: parse_num_i64(vstream.get("bit_rate")).filter(|&b| b > 0),
        pix_fmt: vstream
            .get("pix_fmt")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        color_transfer: vstream
            .get("color_transfer")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        dolby_vision_profile: parse_dovi_profile(vstream),
        field_order: vstream
            .get("field_order")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        audio_codec: astream
            .and_then(|s| s.get("codec_name"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        sample_rate: astream.and_then(|s| parse_num_i64(s.get("sample_rate"))),
        channels: astream.and_then(|s| parse_num_i64(s.get("channels"))),
        channel_layout: astream
            .and_then(|s| s.get("channel_layout"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        audio_bitrate: astream.and_then(|s| parse_num_i64(s.get("bit_rate"))),
        has_audio: astream.is_some(),
        format_tags,
        chapters,
    })
}
