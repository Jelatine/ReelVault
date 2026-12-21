//! Strongly-typed video editing operation models and FFmpeg command planner.

pub mod exec;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputOptions {
    pub storage_id: Option<String>,
    #[serde(default = "default_mode_new")]
    pub mode: String,
    pub title: Option<String>,
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            storage_id: None,
            mode: "new".into(),
            title: None,
        }
    }
}

fn default_mode_new() -> String {
    "new".into()
}
fn default_crf_20() -> u8 {
    20
}
fn default_crf_21() -> u8 {
    21
}
fn default_angle_90() -> i64 {
    90
}
fn default_none() -> String {
    "none".into()
}
fn default_auto() -> String {
    "auto".into()
}
fn default_precise() -> String {
    "precise".into()
}
fn default_h264() -> String {
    "h264".into()
}
fn default_medium() -> String {
    "medium".into()
}
fn default_mp4() -> String {
    "mp4".into()
}
fn default_mp3() -> String {
    "mp3".into()
}
fn default_gif() -> String {
    "gif".into()
}
fn default_adjust() -> String {
    "adjust".into()
}
fn default_text() -> String {
    "text".into()
}
fn default_bottom_right() -> String {
    "bottom-right".into()
}
fn default_white() -> String {
    "#ffffff".into()
}
fn default_black() -> String {
    "#000000".into()
}
fn default_sierra() -> String {
    "sierra2_4a".into()
}
fn default_reverse() -> String {
    "reverse".into()
}
fn default_pip() -> String {
    "pip".into()
}
fn default_contain() -> String {
    "contain".into()
}
fn default_first() -> String {
    "first".into()
}
fn default_source() -> String {
    "source".into()
}
fn default_true() -> bool {
    true
}
fn default_0_5() -> f64 {
    0.5
}
fn default_1_0() -> f64 {
    1.0
}
fn default_2_0() -> f64 {
    2.0
}
fn default_128() -> u32 {
    128
}
fn default_neg12() -> f64 {
    -12.0
}
fn default_neg16() -> f64 {
    -16.0
}
fn default_12() -> u32 {
    12
}
fn default_480() -> u32 {
    480
}
fn default_256() -> u32 {
    256
}
fn default_80() -> u32 {
    80
}
fn default_50_f() -> f64 {
    50.0
}
fn default_2_f() -> f64 {
    2.0
}
fn default_0_65() -> f64 {
    0.65
}
fn default_20_f() -> f64 {
    20.0
}
fn default_32_u() -> u32 {
    32
}
fn default_2_u() -> u32 {
    2
}
fn default_5_u() -> u32 {
    5
}
fn default_15_u() -> u32 {
    15
}
fn default_1280() -> u32 {
    1280
}
fn default_720() -> u32 {
    720
}
fn default_30_f() -> f64 {
    30.0
}
fn default_98_f() -> f64 {
    98.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotateParams {
    #[serde(default = "default_angle_90")]
    pub angle: i64,
    #[serde(default = "default_none")]
    pub flip: String,
    #[serde(default = "default_crf_20")]
    pub crf: u8,
    #[serde(default = "default_auto")]
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressParams {
    #[serde(default = "default_h264")]
    pub codec: String,
    #[serde(default = "default_medium")]
    pub quality: String,
    pub resolution: Option<u32>,
    pub max_fps: Option<f64>,
    pub target_size_mb: Option<f64>,
    #[serde(default = "default_128")]
    pub audio_bitrate: u32,
    #[serde(default = "default_medium")]
    pub preset: String,
    #[serde(default)]
    pub measure_quality: bool,
}

impl Default for CompressParams {
    fn default() -> Self {
        Self {
            codec: "h264".into(),
            quality: "medium".into(),
            resolution: None,
            max_fps: None,
            target_size_mb: None,
            audio_bitrate: 128,
            preset: "medium".into(),
            measure_quality: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CropParams {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_crf_20")]
    pub crf: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeedParams {
    pub factor: f64,
    #[serde(default = "default_crf_20")]
    pub crf: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOp {
    Trim {
        segments: Vec<Segment>,
        #[serde(default = "default_precise")]
        mode: String,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Rotate {
        #[serde(default = "default_angle_90")]
        angle: i64,
        #[serde(default = "default_none")]
        flip: String,
        #[serde(default = "default_crf_20")]
        crf: u8,
        #[serde(default = "default_auto")]
        mode: String,
    },
    Merge {
        video_ids: Vec<String>,
        #[serde(default = "default_auto")]
        mode: String,
        #[serde(default)]
        delete_sources: bool,
        width: Option<u32>,
        height: Option<u32>,
        fps: Option<f64>,
        #[serde(default = "default_crf_21")]
        crf: u8,
        #[serde(default = "default_none")]
        transition: String,
        #[serde(default = "default_0_5")]
        transition_duration: f64,
    },
    Compress {
        #[serde(default = "default_h264")]
        codec: String,
        #[serde(default = "default_medium")]
        quality: String,
        resolution: Option<u32>,
        max_fps: Option<f64>,
        target_size_mb: Option<f64>,
        #[serde(default = "default_128")]
        audio_bitrate: u32,
        #[serde(default = "default_medium")]
        preset: String,
        #[serde(default)]
        measure_quality: bool,
    },
    Mixed {
        trim: Option<Segment>,
        crop: Option<CropParams>,
        rotate: Option<RotateParams>,
        speed: Option<SpeedParams>,
        #[serde(default)]
        mute: bool,
        #[serde(default)]
        compress: CompressParams,
    },
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Speed {
        factor: f64,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Mute {},
    Convert {
        #[serde(default = "default_mp4")]
        format: String,
    },
    ExtractAudio {
        #[serde(default = "default_mp3")]
        format: String,
    },
    EmbedCover {},
    Audio {
        #[serde(default = "default_adjust")]
        mode: String,
        #[serde(default)]
        gain_db: f64,
        #[serde(default = "default_neg12")]
        music_gain_db: f64,
        #[serde(default)]
        normalize: bool,
        #[serde(default = "default_neg16")]
        target_lufs: f64,
        #[serde(default)]
        denoise: f64,
        #[serde(default)]
        fade_in: f64,
        #[serde(default)]
        fade_out: f64,
        audio_asset_id: Option<String>,
        #[serde(default)]
        loop_audio: bool,
        #[serde(default, rename = "loop")]
        loop_flag: bool,
        #[serde(default)]
        offset: f64,
    },
    Watermark {
        #[serde(default = "default_text")]
        mode: String,
        image_asset_id: Option<String>,
        #[serde(default)]
        text: String,
        #[serde(default = "default_bottom_right")]
        position: String,
        #[serde(default = "default_50_f")]
        x: f64,
        #[serde(default = "default_50_f")]
        y: f64,
        #[serde(default = "default_2_f")]
        margin_percent: f64,
        #[serde(default = "default_0_65")]
        opacity: f64,
        #[serde(default = "default_20_f")]
        width_percent: f64,
        #[serde(default = "default_32_u")]
        font_size: u32,
        #[serde(default = "default_white")]
        color: String,
        #[serde(default = "default_2_u")]
        border_width: u32,
        #[serde(default)]
        box_bg: bool,
        #[serde(default, rename = "box")]
        box_flag: bool,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Animation {
        #[serde(default = "default_gif")]
        format: String,
        #[serde(default)]
        start: f64,
        end: f64,
        #[serde(default = "default_12")]
        fps: u32,
        #[serde(default = "default_480")]
        width: u32,
        #[serde(default = "default_true", rename = "loop")]
        loop_anim: bool,
        #[serde(default = "default_256")]
        colors: u32,
        #[serde(default = "default_sierra")]
        dither: String,
        #[serde(default = "default_80")]
        quality: u32,
        #[serde(default)]
        lossless: bool,
    },
    Adjust {
        #[serde(default)]
        brightness: f64,
        #[serde(default = "default_1_0")]
        contrast: f64,
        #[serde(default = "default_1_0")]
        saturation: f64,
        lut_asset_id: Option<String>,
        #[serde(default)]
        denoise: f64,
        #[serde(default)]
        stabilize: bool,
        #[serde(default = "default_5_u")]
        shakiness: u32,
        #[serde(default = "default_15_u")]
        accuracy: u32,
        #[serde(default = "default_15_u")]
        smoothing: u32,
        #[serde(default)]
        zoom: f64,
        #[serde(default = "default_true")]
        autozoom: bool,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Effect {
        #[serde(default = "default_reverse")]
        mode: String,
        #[serde(default)]
        start: f64,
        end: Option<f64>,
        #[serde(default = "default_2_0")]
        duration: f64,
        #[serde(default = "default_0_5")]
        factor: f64,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Composite {
        video_ids: Vec<String>,
        #[serde(default = "default_pip")]
        layout: String,
        #[serde(default = "default_1280")]
        width: u32,
        #[serde(default = "default_720")]
        height: u32,
        #[serde(default = "default_30_f")]
        fps: f64,
        #[serde(default = "default_2_u")]
        columns: u32,
        #[serde(default = "default_contain")]
        fit: String,
        #[serde(default = "default_black")]
        background: String,
        #[serde(default = "default_first")]
        duration_mode: String,
        #[serde(default = "default_source")]
        audio_mode: String,
        #[serde(default)]
        audio_source: usize,
        #[serde(default = "default_30_f")]
        pip_scale: f64,
        #[serde(default = "default_98_f")]
        pip_x: f64,
        #[serde(default = "default_98_f")]
        pip_y: f64,
        #[serde(default = "default_1_0")]
        pip_opacity: f64,
        #[serde(default = "default_crf_20")]
        crf: u8,
    },
    Repair {},
}

impl EditOp {
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::Trim { .. } => "trim",
            Self::Rotate { .. } => "rotate",
            Self::Merge { .. } => "merge",
            Self::Compress { .. } => "compress",
            Self::Mixed { .. } => "mixed",
            Self::Crop { .. } => "crop",
            Self::Speed { .. } => "speed",
            Self::Mute {} => "mute",
            Self::Convert { .. } => "convert",
            Self::ExtractAudio { .. } => "extract_audio",
            Self::EmbedCover {} => "embed_cover",
            Self::Audio { .. } => "audio",
            Self::Watermark { .. } => "watermark",
            Self::Animation { .. } => "animation",
            Self::Adjust { .. } => "adjust",
            Self::Effect { .. } => "effect",
            Self::Composite { .. } => "composite",
            Self::Repair {} => "repair",
        }
    }

    pub fn is_download_only(&self) -> bool {
        matches!(self, Self::Animation { .. } | Self::ExtractAudio { .. })
    }

    pub fn is_multi_source(&self) -> bool {
        matches!(self, Self::Merge { .. } | Self::Composite { .. })
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Trim { segments, .. } => {
                if segments.is_empty() || segments.len() > 50 {
                    return Err("剪辑片段数量须在 1 到 50 之间".into());
                }
                for seg in segments {
                    if !seg.start.is_finite()
                        || !seg.end.is_finite()
                        || seg.start < 0.0
                        || seg.end <= seg.start
                    {
                        return Err("结束时间必须大于开始时间".into());
                    }
                }
            }
            Self::Rotate { angle, flip, .. } => {
                if !matches!(angle, 0 | 90 | 180 | 270) {
                    return Err("旋转角度无效".into());
                }
                if *angle == 0 && flip == "none" {
                    return Err("请选择旋转角度或翻转方向".into());
                }
            }
            Self::Merge {
                video_ids,
                mode,
                transition,
                ..
            } => {
                if video_ids.len() < 2 || video_ids.len() > 50 {
                    return Err("合并需要 2 到 50 个视频".into());
                }
                if transition != "none" && mode == "lossless" {
                    return Err("合并转场需要重新编码，不能使用无损模式".into());
                }
            }
            Self::Crop { width, height, .. } => {
                if *width < 16 || *height < 16 {
                    return Err("裁切宽高至少为 16 像素".into());
                }
            }
            Self::Speed { factor, .. } => {
                if !factor.is_finite() || *factor < 0.25 || *factor > 4.0 {
                    return Err("变速倍率须在 0.25 到 4 之间".into());
                }
            }
            Self::Animation { start, end, .. } => {
                if *end <= *start {
                    return Err("动图片段结束时间必须大于开始时间".into());
                }
            }
            Self::Composite {
                video_ids,
                width,
                height,
                ..
            } => {
                if video_ids.len() < 2 || video_ids.len() > 9 {
                    return Err("拼接需要 2 到 9 个视频".into());
                }
                if width % 2 != 0 || height % 2 != 0 {
                    return Err("拼接画布宽高必须为偶数".into());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn atempo_chain(factor: f64) -> String {
    let mut rem = factor.clamp(0.25, 4.0);
    let mut parts = Vec::new();
    while rem > 2.0 {
        parts.push("atempo=2.0".to_string());
        rem /= 2.0;
    }
    while rem < 0.5 {
        parts.push("atempo=0.5".to_string());
        rem /= 0.5;
    }
    parts.push(format!("atempo={rem:.4}"));
    parts.join(",")
}

pub fn crf_for_quality(codec: &str, quality: &str) -> u8 {
    match (codec, quality) {
        ("h265" | "hevc", "high") => 21,
        ("h265" | "hevc", "low") => 30,
        ("h265" | "hevc", _) => 25,
        ("av1", "high") => 30,
        ("av1", "low") => 42,
        ("av1", _) => 36,
        (_, "high") => 18,
        (_, "low") => 27,
        _ => 22,
    }
}
