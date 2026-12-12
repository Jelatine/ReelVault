"""Presentation timestamps for exact frame navigation and copy-mode cut points."""

from __future__ import annotations

import asyncio
import bisect
import json
import math
from pathlib import Path
from typing import Any
from weakref import WeakValueDictionary

from ..config import Settings
from ..models import new_id
from .ffmpeg import FFmpegError, ProcessHandle, run_command


def parse_timing(data: dict[str, Any]) -> dict[str, list[float]]:
    start = float((data.get("format") or {}).get("start_time") or 0)
    frames, keys = set(), set()
    for frame in data.get("frames") or []:
        raw = frame.get("best_effort_timestamp_time")
        if raw is None:
            continue
        timestamp = round(float(raw) - start, 6)
        if not math.isfinite(timestamp) or timestamp < 0:
            continue
        frames.add(timestamp)
        if frame.get("key_frame") == 1:
            keys.add(timestamp)
    return {"frames": sorted(frames), "keyframes": sorted(keys)}


Index = dict[str, list[float]]
Signature = tuple[str, int, int, int]
_locks: WeakValueDictionary[
    tuple[asyncio.AbstractEventLoop, Path, Signature, bool], asyncio.Lock
] = WeakValueDictionary()
# Keep only the last reasonably sized index. Consumers treat the lists as read-only.
_recent: tuple[Path, Signature, int, int, Index] | None = None


def _signature(source: Path, stream_index: int) -> Signature:
    stat = source.stat()
    return str(source), stat.st_size, stat.st_mtime_ns, stream_index


def _remember(path: Path, signature: Signature, index: Index) -> None:
    global _recent
    if len(index["frames"]) <= 1_000_000:
        stat = path.stat()
        _recent = (path, signature, stat.st_mtime_ns, stat.st_size, index)


def _cached(path: Path, signature: Signature) -> Index | None:
    try:
        stat = path.stat()
        recent = _recent
        if recent and recent[:4] == (path, signature, stat.st_mtime_ns, stat.st_size):
            return recent[4]
        cached = json.loads(path.read_bytes())
        if cached["signature"] == list(signature):
            index = cached["timing"]
            if all(isinstance(index[k], list) and index[k] for k in ("frames", "keyframes")):
                result = {"frames": index["frames"], "keyframes": index["keyframes"]}
                _remember(path, signature, result)
                return result
    except (OSError, ValueError, KeyError, TypeError):
        pass
    return None


def _publish(filename: Path, signature: Signature, stdout: bytes) -> Index:
    timing = parse_timing(json.loads(stdout))
    if not timing["keyframes"]:
        raise FFmpegError("未找到可用关键帧")
    temporary = filename.with_name(f"timing-{new_id()}.tmp")
    try:
        temporary.write_text(json.dumps({"signature": signature, "timing": timing}))
        if _signature(Path(signature[0]), signature[3]) != signature:
            raise RuntimeError("视频文件已变化，请重新载入帧索引")
        temporary.replace(filename)
        _remember(filename, signature, timing)
    finally:
        temporary.unlink(missing_ok=True)
    return timing


def timing_window(index: Index, start: int) -> dict[str, list[float] | int]:
    frames = index["frames"]
    # Include neighbours for stepping across boundaries and sparse VFR gaps.
    first = max(0, bisect.bisect_left(frames, start) - 2)
    stop = bisect.bisect_right(frames, start + 60) + 2
    return {
        "frames": frames[first:stop],
        "keyframes": index["keyframes"],
        "offset": first,
        "total": len(frames),
    }


async def timing_index(
    settings: Settings,
    video_id: str,
    source: Path,
    stream_index: int,
    *,
    keyframes_only: bool = False,
    handle: ProcessHandle | None = None,
) -> dict[str, list[float]]:
    signature = _signature(source, stream_index)
    folder = settings.derived_dir / video_id
    # Jobs own cancellable/pausable subprocesses. Never block interactive reads
    # behind a paused job, or couple independent jobs' cancellation lifetimes.
    if handle is not None:
        await handle.checkpoint()
        return await _load(settings, folder, signature, keyframes_only, handle)
    key = (asyncio.get_running_loop(), folder, signature, keyframes_only)
    lock = _locks.setdefault(key, asyncio.Lock())
    async with lock:
        if _signature(source, stream_index) != signature:
            raise RuntimeError("视频文件已变化，请重新载入帧索引")
        return await _load(settings, folder, signature, keyframes_only, None)


async def _load(
    settings: Settings,
    folder: Path,
    signature: Signature,
    keyframes_only: bool,
    handle: ProcessHandle | None,
) -> Index:
    source, _, _, stream_index = signature
    folder.mkdir(parents=True, exist_ok=True)
    filename = folder / ("keyframes.json" if keyframes_only else "timing.json")
    for candidate in [folder / "timing.json", filename] if keyframes_only else [filename]:
        cached = await asyncio.to_thread(_cached, candidate, signature)
        if cached is not None:
            return cached
    args = [settings.ffprobe, "-v", "error", "-select_streams", str(stream_index)]
    if keyframes_only:
        args += ["-skip_frame", "nokey"]
    args += [
        "-show_frames",
        "-show_format",
        "-show_entries",
        "frame=best_effort_timestamp_time,key_frame:format=start_time",
        "-of",
        "json",
        str(source),
    ]
    result = await run_command(args, handle=handle)
    return await asyncio.to_thread(_publish, filename, signature, result.stdout)


def snap_cut(
    start: float, end: float, keyframes: list[float], duration: float
) -> tuple[float, float]:
    """Start at the preceding keyframe, end at the following one (or EOF)."""
    before = bisect.bisect_right(keyframes, start + 1e-6) - 1
    after = bisect.bisect_left(keyframes, end - 1e-6)
    actual_start = keyframes[before] if before >= 0 else 0.0
    actual_end = keyframes[after] if after < len(keyframes) else duration
    return actual_start, min(actual_end, duration)


def merge_spans(spans: list[tuple[float, float]]) -> list[tuple[float, float]]:
    """Join consecutive spans that keyframe snapping made overlap or touch; keep order."""
    merged: list[tuple[float, float]] = []
    for start, end in spans:
        if merged and merged[-1][0] <= start <= merged[-1][1] + 1e-6:
            merged[-1] = (merged[-1][0], max(merged[-1][1], end))
        else:
            merged.append((start, end))
    return merged
