"""Linux/macOS media correctness and peak RSS benchmark. Run as benchmarks.trim_cases."""

import asyncio
import hashlib
import json
import os
import platform
import subprocess
import sys
import tempfile
import time
from array import array
from pathlib import Path

from reelvault.config import Settings
from reelvault.media import ops, timing
from reelvault.media.ffmpeg import ffmpeg_args
from reelvault.media.probe import probe


def ff(*args):
    return subprocess.check_output(["ffmpeg", "-v", "error", "-y", *args])


def decoded(path):
    return ff("-i", str(path), "-map", "0:v:0", "-fps_mode", "passthrough", "-f", "framemd5", "-")


def measure(args):
    start = time.perf_counter()
    process = subprocess.Popen(ffmpeg_args("ffmpeg", args, progress=False))
    _, status, usage = os.wait4(process.pid, 0)
    process.returncode = os.waitstatus_to_exitcode(status)
    if process.returncode:
        raise subprocess.CalledProcessError(process.returncode, process.args)
    return {
        "export_s": time.perf_counter() - start,
        "peak_rss_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
    }


async def case(root, name):
    path = root / f"{name}.mp4"
    out = root / "out.mp4"
    size, rate = ("3840x2160", 5) if name == "4k" else ("640x360", 25)
    delay = 0.4 if name == "delayed" else 0
    filters = (
        ["-vf", "select='not(mod(n,3))+not(mod(n,5))'", "-fps_mode", "vfr"] if name == "vfr" else []
    )
    ff(
        "-f",
        "lavfi",
        "-i",
        f"testsrc2=size={size}:rate={rate}:duration=16",
        "-itsoffset",
        str(delay),
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=15.6",
        *filters,
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        str(12 * rate),
        "-sc_threshold",
        "0",
        "-c:a",
        "aac",
        str(path),
    )
    info = await probe("ffprobe", str(path))
    settings = Settings(data_dir=root / "data")
    start = time.perf_counter()
    index = await timing.timing_index(settings, name, path, 0)
    cold = time.perf_counter() - start
    cache = settings.derived_dir / name / "timing.json"
    cache.write_bytes(b'{"signature":')
    assert await timing.timing_index(settings, name, path, 0) == index
    segments = [ops.Segment(start=0, end=1.2), ops.Segment(start=13.2, end=14.4)]
    plan = ops.plan_trim(ops.TrimParams(segments=segments, crf=0), (path, info), out)
    result = measure(plan.commands[0])
    expected = [
        i for seg in segments for i, t in enumerate(index["frames"]) if seg.start <= t < seg.end
    ]

    # Decode the selected source frames independently from the trim plan.
    def hashes(data):
        return [x.split(b",")[-1].strip() for x in data.splitlines() if not x.startswith(b"#")]

    frames = hashes(decoded(path))
    actual = hashes(decoded(out))
    pcm = array(
        "h", ff("-i", str(out), "-map", "0:a:0", "-ar", "48000", "-ac", "1", "-f", "s16le", "-")
    )
    onset = next(i for i, x in enumerate(pcm) if abs(x) > 500) / 48000
    result.update(
        name=name,
        cold_index_s=cold,
        frames=len(actual),
        expected=len(expected),
        cuts_match=actual == [frames[i] for i in expected],
        digest=hashlib.sha256(b"".join(actual)).hexdigest(),
        audio_onset_s=onset,
        audio_duration_s=len(pcm) / 48000,
        sync_ok=abs(onset - delay) < 0.03 and abs(len(pcm) / 48000 - 2.4) < 0.05,
        cache_rebuilt=True,
    )
    return result


async def main():
    with tempfile.TemporaryDirectory() as folder:
        rows = [await case(Path(folder), name) for name in ("long-gop", "vfr", "delayed", "4k")]
        print(
            json.dumps(
                {
                    "platform": platform.platform(),
                    "machine": platform.machine(),
                    "ffmpeg": subprocess.check_output(
                        ["ffmpeg", "-version"], text=True
                    ).splitlines()[0],
                    "runs": rows,
                },
                indent=2,
            )
        )
        if not all(row["cuts_match"] and row["sync_ok"] for row in rows):
            raise SystemExit("Check frame selection and audio alignment")


if __name__ == "__main__":
    asyncio.run(main())
