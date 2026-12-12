"""Hardware encoding of existing software-filter plans, with whole-plan fallback."""

from __future__ import annotations

import asyncio
import math
import re
import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager, suppress
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .ffmpeg import (
    AV1_TWO_PASS_UNSUPPORTED,
    FFmpegError,
    FFmpegOperationalError,
    ProcessHandle,
    ProgressCallback,
    ffmpeg_args,
    run_command,
)
from .probe import MediaInfo

# Label, then the hardware counterparts of SOFTWARE in order; VideoToolbox has no AV1.
FAMILIES: dict[str, tuple[str, str, str, str | None]] = {
    "videotoolbox": ("VideoToolbox (macOS)", "h264_videotoolbox", "hevc_videotoolbox", None),
    "qsv": ("Intel QSV", "h264_qsv", "hevc_qsv", "av1_qsv"),
    "vaapi": ("VAAPI (Linux)", "h264_vaapi", "hevc_vaapi", "av1_vaapi"),
    "nvenc": ("NVIDIA NVENC", "h264_nvenc", "hevc_nvenc", "av1_nvenc"),
}
SOFTWARE = ("libx264", "libx265", "libsvtav1")
# Windows FFmpeg builds compile VAAPI through libva-win32, but there is no render device.
UNSUPPORTED = {"win32": {"vaapi"}}
PROBE_TIMEOUT = 30


def supported(family: str) -> bool:
    return family not in UNSUPPORTED.get(sys.platform, set())


async def detect_encoders(ffmpeg: str) -> set[str]:
    try:
        result = await run_command([ffmpeg, "-hide_banner", "-encoders"], timeout=30)
    except (FFmpegError, OSError):
        return set()
    return set(re.findall(r"^\s*V\S{5}\s+(\S+)", result.stdout.decode(errors="replace"), re.M))


def software_encoder(args: list[str]) -> str | None:
    for i, arg in enumerate(args[:-1]):
        if arg == "-c:v" and args[i + 1] in SOFTWARE:
            return args[i + 1]
    return None


def family_encoder(family: str, software: str) -> str | None:
    return FAMILIES[family][1 + SOFTWARE.index(software)]


def family_encoders(family: str) -> list[str]:
    return [encoder for encoder in FAMILIES[family][1:] if encoder]


# Hardware decoders paired with each encoder family. Unsupported codecs (images, lavfi)
# silently decode in software; a missing device fails, so callers retry without it.
DECODERS = {"videotoolbox": "videotoolbox", "nvenc": "cuda", "vaapi": "vaapi"}


# Hardware frame pixel format and matching device-side scaler.
DEVICE_FILTERS = {
    "videotoolbox": ("videotoolbox_vld", "scale_vt"),
    "nvenc": ("cuda", "scale_cuda"),
    "vaapi": ("vaapi", "scale_vaapi"),
}


def _device_compatible(args: list[str], info: MediaInfo | None, allow_scale: bool) -> bool:
    # The device path bypasses format=yuv420p. Only do this when the decoded
    # picture already has the requested bit depth, chroma and orientation.
    return bool(
        info
        and info.video_codec in {"h264", "hevc"}
        and info.pix_fmt == "yuv420p"
        and info.color_range != "pc"
        and not (info.rotation or info.is_hdr or info.interlaced or info.dolby_vision_profile)
        and args.count("-i") == args.count("-c:v") == args.count("-vf") == 1
        and "-filter_complex" not in args
        and "-filter:v" not in args
        and software_encoder(args) in {"libx264", "libx265"}
        and (allow_scale or args[args.index("-vf") + 1] == "format=yuv420p")
        and re.fullmatch(r"(?:scale=[0-9]+:[0-9]+,)?format=yuv420p", args[args.index("-vf") + 1])
    )


def hardware_command(
    args: list[str], family: str, device: str, *, decode: bool = False, device_frames: bool = False
) -> list[str]:
    """Swap software encoders for ``family``; supports multiple outputs per command.

    Each output must map its video before its other streams, as VAAPI uploads the
    first ``-map [label]`` following the previous output's ``-c:v``.
    """
    software = software_encoder(args)
    encoder = family_encoder(family, software) if software else None
    if not software or not encoder:
        return list(args)
    av1 = software == "libsvtav1"
    crf = int(args[args.index("-crf") + 1]) if "-crf" in args else 23
    if av1:
        # SVT-AV1 CRF is 0-63; hardware AV1 quantizers use the 0-255 qindex scale.
        crf = min(255, crf * 4)
    bitrate = "-b:v" in args
    # 10-bit output is only requested for HEVC and AV1; every family encodes it as P010.
    ten_bit = software != "libx264" and any(
        args[i] == "-pix_fmt" and args[i + 1] == "yuv420p10le" for i in range(len(args) - 1)
    )
    # AV1 Main profile already covers 10 bits.
    main10 = ["-profile:v", "main10"] if ten_bit and not av1 else []
    if family == "videotoolbox":
        quality = max(1, min(100, round(100 - crf * 100 / 51)))
        rate = [] if bitrate else ["-q:v", str(quality)]
        options = ["-allow_sw", "0", *rate, "-pix_fmt", "p010le" if ten_bit else "yuv420p"]
    elif family == "qsv":
        rate = [] if bitrate else ["-global_quality", str(max(1, crf))]
        options = [*rate, "-preset", "medium", "-pix_fmt", "p010le" if ten_bit else "nv12"]
        if "-force_key_frames" in args:
            options += ["-forced_idr", "1"]
    elif family == "nvenc":
        rate = ["-rc", "vbr"] if bitrate else ["-rc", "constqp", "-qp", str(crf)]
        options = [*rate, "-preset", "p4", "-pix_fmt", "p010le" if ten_bit else "yuv420p"]
        if "-force_key_frames" in args:
            options += ["-forced-idr", "1"]
    else:
        options = ["-rc_mode", "VBR"] if bitrate else ["-rc_mode", "CQP", "-qp", str(crf)]
    options += main10
    dropped = {"-preset", "-crf", "-pix_fmt"}
    if family == "nvenc":
        # NVENC counts its B-frames against the level's DPB, so -refs 3 with -level 4.0
        # is rejected at 1080p ("Invalid Level"); the encoder picks refs within the level.
        dropped.add("-refs")
    result = []
    i = 0
    while i < len(args):
        if args[i] in dropped:
            i += 2
        elif args[i] == "-c:v":
            result.extend(["-c:v", encoder, *options])
            i += 2
        elif args[i] == "-i" and decode and family in DECODERS:
            result.extend(["-hwaccel", DECODERS[family]])
            if family == "vaapi":
                result.extend(["-hwaccel_device", device])
            result.extend(args[i : i + 2])
            i += 2
        else:
            result.append(args[i])
            i += 1
    if device_frames:
        pixel_format, scaler = DEVICE_FILTERS[family]
        pos = result.index("-i")
        result[pos:pos] = ["-hwaccel_output_format", pixel_format]
        pos = result.index("-vf")
        chain = result[pos + 1]
        if chain.startswith("scale="):
            result[pos + 1] = scaler + "=" + chain.split("=", 1)[1].split(",")[0]
        else:
            del result[pos : pos + 2]
        if "-pix_fmt" in result:
            result[result.index("-pix_fmt") + 1] = pixel_format
        return result
    if family == "vaapi":
        result = ["-vaapi_device", device, *result]
        upload = f"format={'p010' if ten_bit else 'nv12'},hwupload"
        if "-filter_complex" in result:
            pos = result.index("-filter_complex") + 1
            pending = True
            for j in range(len(result) - 1):
                if result[j] == "-c:v":
                    pending = True
                elif pending and result[j] == "-map" and result[j + 1].startswith("["):
                    label = result[j + 1]
                    hw = f"[rv_hw{label[1:]}"
                    result[pos] += f";{label}{upload}{hw}"
                    result[j + 1] = hw
                    pending = False
        else:
            flag = "-vf" if "-vf" in result else "-filter:v" if "-filter:v" in result else None
            if flag:
                pos = result.index(flag) + 1
                result[pos] += "," + upload
            else:
                result[-1:-1] = ["-vf", upload]
    return result


class TargetMissed(FFmpegError):
    """A hardware target-size encode finished but stayed too large."""


# Hardware encoders have no stats-file two-pass; a single VBR pass may miss the target,
# so it is accepted within this margin and corrected once by the measured ratio.
TARGET_TOLERANCE = 1.08


def single_pass(args: list[str]) -> list[str]:
    """The final pass of a software two-pass command, without its statistics options."""
    result: list[str] = []
    i = 0
    while i < len(args):
        if args[i] in {"-pass", "-passlogfile"} or (
            args[i] == "-x265-params" and "pass=" in args[i + 1]
        ):
            i += 2
            continue
        result.append(args[i])
        i += 1
    return result


def scale_bitrate(args: list[str], factor: float) -> list[str]:
    result = list(args)
    for i, arg in enumerate(result[:-1]):
        if arg in {"-b:v", "-maxrate", "-bufsize"}:
            value = result[i + 1]
            kilo = value.endswith("k")
            number = float(value[:-1] if kilo else value) * factor
            result[i + 1] = f"{max(1, round(number))}{'k' if kilo else ''}"
    return result


@dataclass
class EncoderRuntime:
    ffmpeg: str
    compiled: set[str] = field(default_factory=set)
    device: str = "/dev/dri/renderD128"
    outcomes: dict[str, dict[str, Any]] = field(default_factory=dict)
    # Encoders whose startup check failed; auto mode skips them until one succeeds.
    unavailable: set[str] = field(default_factory=set)
    probing: bool = False
    max_hardware_jobs: int = 2
    hardware_scale: bool = False
    _hardware_slots: asyncio.Semaphore = field(init=False, repr=False)

    def __post_init__(self) -> None:
        self._hardware_slots = asyncio.Semaphore(self.max_hardware_jobs)

    @asynccontextmanager
    async def hardware_slot(self, handle: ProcessHandle | None) -> AsyncIterator[None]:
        """A waiting job remains cancellable even if all GPU slots are occupied."""
        pending = asyncio.create_task(self._hardware_slots.acquire())
        try:
            while not pending.done():
                if handle:
                    await handle.checkpoint()
                await asyncio.wait({pending}, timeout=0.2)
            await pending
            if handle:
                await handle.checkpoint()
            yield
        finally:
            if not pending.done():
                pending.cancel()
            await asyncio.gather(pending, return_exceptions=True)
            if not pending.cancelled() and pending.exception() is None:
                self._hardware_slots.release()

    def choices(self, requested: str, software: str) -> list[str]:
        families = list(FAMILIES) if requested == "auto" else [requested]
        return [
            f
            for f in families
            if f in FAMILIES
            and supported(f)
            and (encoder := family_encoder(f, software))
            and encoder in self.compiled
            and not (requested == "auto" and encoder in self.unavailable)
        ]

    async def verify(self) -> None:
        """Encode a few synthetic frames with each compiled hardware encoder.

        ``-encoders`` only lists what FFmpeg was built with; without this check, auto
        mode would fail over through absent devices on every job.
        """
        self.probing = True
        try:
            for family, spec in FAMILIES.items():
                if not supported(family):
                    continue
                for software, encoder in zip(SOFTWARE, spec[1:], strict=True):
                    if not encoder or encoder not in self.compiled:
                        continue
                    args = ["-f", "lavfi", "-i", "color=s=256x256:d=0.2", "-c:v", software]
                    args = hardware_command([*args, "-f", "null", "-"], family, self.device)
                    try:
                        async with self.hardware_slot(None):
                            await asyncio.wait_for(
                                run_command(ffmpeg_args(self.ffmpeg, args, progress=False)),
                                PROBE_TIMEOUT,
                            )
                    except (FFmpegError, OSError, TimeoutError) as error:
                        message = str(error)[-1000:] or f"设备检测超过 {PROBE_TIMEOUT} 秒"
                        self.outcomes[encoder] = {"usable": False, "error": message}
                        self.unavailable.add(encoder)
                    else:
                        self.outcomes[encoder] = {"usable": True, "error": None}
                        self.unavailable.discard(encoder)
        finally:
            self.probing = False

    def status(self, selected: str) -> dict[str, Any]:
        return {
            "selected": selected,
            "vaapi_device": self.device,
            "probing": self.probing,
            "families": [
                {
                    "value": family,
                    "label": spec[0],
                    "supported": supported(family),
                    "encoders": [
                        {
                            "name": encoder,
                            "compiled": encoder in self.compiled,
                            **self.outcomes.get(encoder, {"usable": None, "error": None}),
                        }
                        for encoder in family_encoders(family)
                    ],
                }
                for family, spec in FAMILIES.items()
            ],
        }

    async def run(
        self,
        commands: list[list[str]],
        requested: str,
        *,
        duration: float = 0,
        handle: ProcessHandle | None = None,
        on_progress: ProgressCallback | None = None,
        cwd: Path | None = None,
        target_bytes: int | None = None,
        compression_source: MediaInfo | None = None,
    ) -> dict[str, Any]:
        """``target_bytes`` lets a two-pass target-size plan use one hardware VBR pass."""
        software = next((enc for args in commands if (enc := software_encoder(args))), None)
        families = self.choices(requested, software) if software and requested != "software" else []
        fallback = None
        hardware_plan = commands
        if software and requested != "software":
            if any("-pass" in args or "-x265-params" in args for args in commands):
                if target_bytes and families:
                    hardware_plan = [single_pass(commands[-1])]
                else:
                    families = []
                    fallback = "目标大小压缩使用软件两遍编码"
            elif not families:
                fallback = "所选硬件编码器未编译，使用软件编码"
        sized = hardware_plan is not commands

        async def execute(planned: list[list[str]]) -> None:
            count = len(planned)
            durations = []
            for args in planned:
                # Piece effects carry their own -t. Normalisation and final encoding
                # otherwise use the plan duration; two passes each count once.
                value = duration
                for index, option in enumerate(args[:-1]):
                    if option == "-t":
                        with suppress(ValueError):
                            value = float(args[index + 1])
                durations.append(value if math.isfinite(value) and value > 0 else 1.0)
            total = sum(durations)
            completed = 0.0
            for i, args in enumerate(planned):
                if handle and handle.on_log:
                    handle.on_log(f"FFmpeg 执行步骤 {i + 1}/{count}", "info")
                callback = (
                    (
                        lambda value, start=completed, weight=durations[i]: on_progress(
                            (start + max(0.0, min(1.0, value)) * weight) / total
                        )
                    )
                    if on_progress
                    else None
                )
                await run_command(
                    ffmpeg_args(self.ffmpeg, args),
                    duration=durations[i],
                    on_progress=callback,
                    handle=handle,
                    cwd=cwd,
                )
                if (
                    "-c:v" in args
                    and args[args.index("-c:v") + 1] == "libsvtav1"
                    and "-pass" in args
                    and args[args.index("-pass") + 1] == "1"
                ):
                    log = Path(args[args.index("-passlogfile") + 1] + "-0.log")
                    if not log.is_absolute() and cwd:
                        log = cwd / log
                    if not log.is_file() or log.stat().st_size == 0:
                        raise FFmpegOperationalError(AV1_TWO_PASS_UNSUPPORTED)
                completed += durations[i]
                if on_progress:
                    on_progress(completed / total)

        can_keep_frames = len(hardware_plan) == 1 and _device_compatible(
            hardware_plan[0], compression_source, self.hardware_scale
        )
        attempts = []
        for family in families:
            if not software or not (chosen := family_encoder(family, software)):
                continue
            if can_keep_frames and family in DEVICE_FILTERS:
                attempts.append((family, chosen, True, True))
            if family in DECODERS:
                attempts.append((family, chosen, True, False))
            attempts.append((family, chosen, False, False))

        def adapt(args: list[str], family: str, decode: bool, device_frames: bool) -> list[str]:
            changed = hardware_command(
                args, family, self.device, decode=decode, device_frames=device_frames
            )
            if sized and family == "nvenc":
                # Two-pass rate control inside a single NVENC encode.
                changed[-1:-1] = ["-multipass", "fullres"]
            return changed

        def output_size(args: list[str]) -> int:
            out = Path(args[-1])
            if not out.is_absolute() and cwd:
                out = cwd / out
            return out.stat().st_size

        for family, chosen, decode, device_frames in attempts:
            try:
                async with self.hardware_slot(handle):
                    planned = hardware_plan
                    await execute([adapt(args, family, decode, device_frames) for args in planned])
                    passes = 1
                    if sized and target_bytes:
                        size = output_size(planned[-1])
                        if size > target_bytes * TARGET_TOLERANCE:
                            # Correct once by the measured ratio, with a little headroom.
                            planned = [scale_bitrate(planned[-1], target_bytes / size * 0.97)]
                            if handle and handle.on_log:
                                handle.on_log(
                                    f"硬件编码结果超出目标大小 {size / target_bytes:.0%}，"
                                    "按比例降低码率重新编码",
                                    "info",
                                )
                            await execute(
                                [adapt(args, family, decode, device_frames) for args in planned]
                            )
                            passes = 2
                            size = output_size(planned[-1])
                        if size > target_bytes * TARGET_TOLERANCE:
                            raise TargetMissed(f"硬件编码仍超出目标大小 {size / target_bytes:.0%}")
                self.outcomes[chosen] = {"usable": True, "error": None}
                self.unavailable.discard(chosen)
                return {
                    "requested": requested,
                    "encoder": chosen,
                    "decoder": DECODERS[family] if decode else None,
                    **({"device_frames": True} if device_frames else {}),
                    "fallback": None,
                    **({"hardware_passes": passes} if sized else {}),
                }
            except TargetMissed as error:
                # The device works; software two-pass hits the size more precisely.
                fallback = str(error)
                break
            except FFmpegOperationalError:
                raise
            except FFmpegError as error:
                fallback = str(error)[-1000:]
                self.outcomes[chosen] = {"usable": False, "error": fallback}
                if handle and handle.on_log:
                    handle.on_log(
                        f"硬件处理失败（{chosen}），正在尝试其他解码或编码方式", "warning"
                    )
                # Retry original commands from the beginning, overwriting partial outputs;
                # a failed hardware decode retries the same encoder with software decoding.
                # Cancellation and process-launch errors must not start another encode.
        if fallback and handle and handle.on_log:
            handle.on_log(f"使用软件编码：{fallback}", "warning")
        await execute(commands)
        # Encoders without hardware counterparts (e.g. libsvtav1) are reported as run.
        named = next(
            (a[i + 1] for a in commands for i in range(len(a) - 1) if a[i] == "-c:v"), None
        )
        return {
            "requested": requested,
            "encoder": software or (named if named and named != "copy" else "copy/other"),
            "decoder": None,
            "fallback": fallback,
        }
