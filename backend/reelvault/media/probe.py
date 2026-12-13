from __future__ import annotations

import math
from dataclasses import dataclass, field
from typing import Any

from .ffmpeg import FFmpegError, ProcessHandle, ffprobe_json

BROWSER_CONTAINERS = {"mp4", "mov", "webm", "m4v"}
BROWSER_VIDEO_CODECS = {"h264", "vp8", "vp9", "av1"}
BROWSER_AUDIO_CODECS = {"aac", "mp3", "opus", "vorbis"}
MP4_AUDIO_CODECS = {"aac", "mp3", "opus", "alac", "ac3"}


STANDARD_RATES = (23.976, 24.0, 25.0, 29.97, 30.0, 48.0, 50.0, 59.94, 60.0, 120.0)


@dataclass
class MediaInfo:
    duration: float = 0
    size: int = 0
    bitrate: int = 0
    container: str = ""
    # Coded size of the video stream.
    coded_width: int = 0
    coded_height: int = 0
    # Size after applying the rotation metadata (what the viewer sees).
    width: int = 0
    height: int = 0
    rotation: int = 0
    fps: float = 0
    # Nominal (r_frame_rate) rate; differs from the average rate for variable frame rate.
    nominal_fps: float = 0
    video_codec: str = ""
    # Sample entry / FourCC, e.g. hvc1 or hev1 for HEVC in MP4.
    video_tag: str = ""
    video_index: int = 0
    pix_fmt: str = ""
    field_order: str = ""
    video_profile: str = ""
    video_level: int = 0
    video_bitrate: int = 0
    color_transfer: str = ""
    color_primaries: str = ""
    color_space: str = ""
    color_range: str = ""
    # Dolby Vision configuration record: profile and base-layer compatibility id.
    dolby_vision_profile: int = 0
    dolby_vision_compatibility: int = 0
    audio_codec: str | None = None
    audio_index: int | None = None
    sample_rate: int = 0
    channels: int = 0
    channel_layout: str = ""
    audio_bitrate: int = 0
    audio_delay: float = 0
    video_delay: float = 0
    video_duration: float = 0
    # Decoder reorder delay; FFmpeg's input seek backs off when it is non-zero.
    video_has_b_frames: bool = False
    extra: dict[str, Any] = field(default_factory=dict)

    @property
    def has_audio(self) -> bool:
        return self.audio_codec is not None

    @property
    def is_hdr(self) -> bool:
        return self.color_transfer in {"smpte2084", "arib-std-b67"}

    @property
    def dolby_vision_only(self) -> bool:
        """Dolby Vision without an HDR10/HLG/SDR base layer (profile 5): its colours
        need the dynamic metadata, so plain decoders show green and purple."""
        return self.dolby_vision_profile > 0 and self.dolby_vision_compatibility == 0

    @property
    def variable_frame_rate(self) -> bool:
        return (
            self.fps > 0
            and self.nominal_fps > 0
            and abs(self.nominal_fps - self.fps) > 0.01 * self.fps
        )

    @property
    def output_fps(self) -> float:
        """Constant rate for re-timed outputs: VFR sources use their nominal rate."""
        if not self.variable_frame_rate:
            return self.fps
        if self.nominal_fps <= 120:
            return self.nominal_fps
        # Some VFR files report the timebase (e.g. 90000) as their nominal rate.
        return min(STANDARD_RATES, key=lambda rate: abs(rate - self.fps))

    @property
    def interlaced(self) -> bool:
        return self.field_order in {"tt", "bb", "tb", "bt"}

    @property
    def high_bit_depth(self) -> bool:
        return any(depth in self.pix_fmt for depth in ("p10", "p12", "p010", "p016"))

    @property
    def browser_playable(self) -> bool:
        return (
            self.container in BROWSER_CONTAINERS
            and not self.is_hdr
            and self.video_codec in BROWSER_VIDEO_CODECS
            and (self.audio_codec is None or self.audio_codec in BROWSER_AUDIO_CODECS)
        )

    @property
    def hevc_remuxable(self) -> bool:
        """SDR HEVC that HEVC-capable browsers play once it is in MP4 as hvc1."""
        return (
            self.video_codec == "hevc"
            and not self.is_hdr
            and not self.dolby_vision_only
            and (self.audio_codec is None or self.audio_codec in {"aac", "mp3", "opus"})
        )

    @property
    def hevc_direct(self) -> bool:
        """The original already is such an MP4; no copy is needed for those browsers."""
        return (
            self.hevc_remuxable
            and self.container in {"mp4", "mov", "m4v"}
            and self.video_tag == "hvc1"
        )

    @property
    def remuxable_to_mp4(self) -> bool:
        """Codecs are fine for the browser; only the container is the problem."""
        return self.video_codec in {"h264", "av1"} and (
            self.audio_codec is None or self.audio_codec in {"aac", "mp3", "opus"}
        )

    def to_meta(self) -> dict[str, Any]:
        return {
            **self.extra,
            "rotation": self.rotation,
            "coded_width": self.coded_width,
            "coded_height": self.coded_height,
            "video_index": self.video_index,
            "audio_index": self.audio_index,
            "pix_fmt": self.pix_fmt,
            "video_tag": self.video_tag,
            "field_order": self.field_order,
            "nominal_fps": self.nominal_fps,
            "variable_frame_rate": self.variable_frame_rate,
            "video_profile": self.video_profile,
            "video_level": self.video_level,
            "video_bitrate": self.video_bitrate,
            "color_transfer": self.color_transfer,
            "color_primaries": self.color_primaries,
            "color_space": self.color_space,
            "color_range": self.color_range,
            "dolby_vision_profile": self.dolby_vision_profile,
            "dolby_vision_compatibility": self.dolby_vision_compatibility,
            "sample_rate": self.sample_rate,
            "channels": self.channels,
            "channel_layout": self.channel_layout,
            "audio_bitrate": self.audio_bitrate,
            "audio_delay": self.audio_delay,
        }


def _parse_rate(rate: str | None) -> float:
    if not rate or rate == "0/0":
        return 0.0
    if "/" in rate:
        num, den = rate.split("/", 1)
        try:
            return float(num) / float(den) if float(den) else 0.0
        except ValueError:
            return 0.0
    try:
        return float(rate)
    except ValueError:
        return 0.0


def _rotation(stream: dict[str, Any]) -> int:
    rot: float = 0
    for sd in stream.get("side_data_list") or []:
        if "rotation" in sd:
            rot = float(sd["rotation"])
            break
    else:
        tag = (stream.get("tags") or {}).get("rotate")
        if tag:
            # The legacy tag is clockwise; display-matrix rotation is counter-clockwise.
            rot = -float(tag)
    return int(round(rot)) % 360


def _container(format_name: str, path: str) -> str:
    names = format_name.split(",")
    ext = path.rsplit(".", 1)[-1].lower() if "." in path else ""
    if "mp4" in names or "mov" in names:
        return ext if ext in {"mp4", "mov", "m4v"} else "mp4"
    if "matroska" in names or "webm" in names:
        return "webm" if ext == "webm" else "mkv"
    return names[0] if names else ext


def parse_probe(data: dict[str, Any], path: str = "") -> MediaInfo:
    fmt = data.get("format") or {}
    info = MediaInfo()
    info.duration = float(fmt.get("duration") or 0)
    info.size = int(fmt.get("size") or 0)
    info.bitrate = int(fmt.get("bit_rate") or 0)
    info.container = _container(fmt.get("format_name", ""), path)

    video = None
    audio = None
    for s in data.get("streams") or []:
        kind = s.get("codec_type")
        if kind == "video" and video is None:
            if (s.get("disposition") or {}).get("attached_pic"):
                continue
            video = s
        elif kind == "audio" and audio is None:
            audio = s
    if video is None:
        raise FFmpegError("文件中没有视频流")

    info.video_index = int(video.get("index", 0))
    info.video_delay = float(video.get("start_time") or 0) - float(fmt.get("start_time") or 0)
    info.video_duration = float(video.get("duration") or 0)
    info.extra = {**(fmt.get("tags") or {}), **(video.get("tags") or {})}
    info.extra["subtitle_streams"] = subtitle_streams(data)
    info.extra["chapters"] = embedded_chapters(data)
    info.extra["audio_streams"] = [
        {"index": int(s["index"]), "codec": s.get("codec_name") or "unknown"}
        for s in data.get("streams") or []
        if s.get("codec_type") == "audio"
    ]
    info.video_codec = video.get("codec_name", "")
    info.video_tag = video.get("codec_tag_string", "")
    info.pix_fmt = video.get("pix_fmt", "")
    info.field_order = video.get("field_order", "")
    info.video_has_b_frames = int(video.get("has_b_frames") or 0) > 0
    info.video_profile = video.get("profile", "")
    # ffprobe reports unknown levels as -99.
    info.video_level = max(0, int(video.get("level") or 0))
    info.video_bitrate = int(video.get("bit_rate") or 0)
    info.color_transfer = video.get("color_transfer", "")
    info.color_primaries = video.get("color_primaries", "")
    info.color_space = video.get("color_space", "")
    info.color_range = video.get("color_range", "")
    for side_data in video.get("side_data_list") or []:
        if side_data.get("side_data_type") == "DOVI configuration record":
            info.dolby_vision_profile = int(side_data.get("dv_profile") or 0)
            info.dolby_vision_compatibility = int(
                side_data.get("dv_bl_signal_compatibility_id") or 0
            )
    info.coded_width = int(video.get("width") or 0)
    info.coded_height = int(video.get("height") or 0)
    info.rotation = _rotation(video)
    if info.rotation in (90, 270):
        info.width, info.height = info.coded_height, info.coded_width
    else:
        info.width, info.height = info.coded_width, info.coded_height
    info.fps = round(
        _parse_rate(video.get("avg_frame_rate")) or _parse_rate(video.get("r_frame_rate")), 3
    )
    info.nominal_fps = round(_parse_rate(video.get("r_frame_rate")), 3)
    if not info.duration:
        info.duration = float(video.get("duration") or 0)

    if audio is not None:
        info.audio_codec = audio.get("codec_name") or "unknown"
        info.audio_index = int(audio.get("index", 0))
        info.sample_rate = int(audio.get("sample_rate") or 0)
        info.channels = int(audio.get("channels") or 0)
        info.channel_layout = audio.get("channel_layout", "")
        info.audio_bitrate = int(audio.get("bit_rate") or 0)
        info.audio_delay = float(audio.get("start_time") or 0) - float(fmt.get("start_time") or 0)
    return info


async def probe(ffprobe: str, path: str, handle: ProcessHandle | None = None) -> MediaInfo:
    return parse_probe(await ffprobe_json(ffprobe, path, handle), path)


def embedded_chapters(data: dict[str, Any]) -> list[dict[str, Any]]:
    """Container chapters on the same timeline as frame timestamps (format start = 0)."""
    offset = float((data.get("format") or {}).get("start_time") or 0)
    result: list[dict[str, Any]] = []
    for chapter in data.get("chapters") or []:
        try:
            start, end = float(chapter["start_time"]) - offset, float(chapter["end_time"]) - offset
        except (KeyError, TypeError, ValueError):
            continue
        if not (math.isfinite(start) and math.isfinite(end)):
            continue
        start, end = max(0.0, start), max(0.0, end)
        if end <= start:
            continue
        title = str((chapter.get("tags") or {}).get("title") or "").strip()[:128]
        result.append(
            {
                "start": round(start, 6),
                "end": round(end, 6),
                "title": title or f"章节 {len(result) + 1}",
            }
        )
    return sorted(result, key=lambda chapter: chapter["start"])


def subtitle_streams(data: dict[str, Any]) -> list[dict[str, Any]]:
    result: list[dict[str, Any]] = []
    for stream in data.get("streams", []):
        if stream.get("codec_type") != "subtitle":
            continue
        tags = stream.get("tags") or {}
        codec = stream.get("codec_name", "")
        result.append(
            {
                "index": int(stream["index"]),
                "subtitle_index": len(result),
                "codec": codec,
                "language": tags.get("language", "und"),
                "label": tags.get("title") or f"内封字幕 {len(result) + 1}",
                "text": codec in {"subrip", "ass", "ssa", "webvtt", "mov_text", "text"},
            }
        )
    return result
