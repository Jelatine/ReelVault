"""Measure real H.264 device paths. A failed hardware path always fails the report."""

import argparse
import asyncio
import json
import platform
import re
import subprocess
import tempfile
import time
from pathlib import Path

from reelvault.media import encoding, ops
from reelvault.media.ffmpeg import ffmpeg_args
from reelvault.media.probe import probe
from reelvault.media.quality import measure_quality


def candidate(args: list[str], family: str, device: str, direct: bool) -> list[str]:
    if family != "qsv" or not direct:
        return encoding.hardware_command(args, family, device, decode=True, device_frames=direct)
    # Experimental QSV initialization is isolated from production. FFmpeg
    # selects a native child device on Windows, or a VAAPI child on Linux.
    cmd = encoding.hardware_command(args, "qsv", device)
    pos = cmd.index("-i")
    init = "qsv=rv:hw"
    if platform.system() == "Linux":
        init += f",child_device={device}"
    cmd[pos:pos] = [
        "-init_hw_device",
        init,
        "-hwaccel",
        "qsv",
        "-hwaccel_device",
        "rv",
        "-hwaccel_output_format",
        "qsv",
    ]
    vf = cmd.index("-vf")
    chain = cmd[vf + 1]
    if chain.startswith("scale="):
        cmd[vf + 1] = chain.split(",")[0].replace("scale=", "scale_qsv=")
    else:
        del cmd[vf : vf + 2]
    cmd[cmd.index("-pix_fmt") + 1] = "qsv"
    return cmd


async def measure(source, info, family, device, resolution, direct):
    out = source.with_name("out.mp4")
    plan = ops.plan_compress(
        ops.CompressParams(resolution=resolution), (source, info), out, out.parent
    )
    args = candidate(plan.commands[0], family, device, direct)
    command = ffmpeg_args("ffmpeg", ["-benchmark", *args], progress=False, loglevel="info")
    start = time.perf_counter()
    process = subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=120)
    elapsed = time.perf_counter() - start
    if process.returncode:
        raise RuntimeError(process.stderr[-1200:])
    match = re.search(r"bench:\s+utime=([\d.]+)s\s+stime=([\d.]+)s", process.stderr)
    if not match:
        raise RuntimeError("missing FFmpeg CPU counters")
    encoded = await probe("ffprobe", str(out))
    expected = (640, 360) if resolution else (1280, 720)
    if (
        (encoded.width, encoded.height) != expected
        or encoded.video_codec != "h264"
        or encoded.audio_codec != "aac"
        or abs(encoded.duration - info.duration) > 0.1
    ):
        raise RuntimeError("unexpected streams, dimensions or duration")
    quality = await measure_quality("ffmpeg", (out, encoded), (source, info), "ssim")
    if not quality:
        raise RuntimeError("missing SSIM")
    return {
        "elapsed_s": elapsed,
        "cpu_s": sum(map(float, match.groups())),
        "bytes": out.stat().st_size,
        "ssim": quality["score"],
        "encoder": args[args.index("-c:v") + 1],
    }


async def compare(family, device, repeats):
    report = {
        "platform": platform.platform(),
        "family": family,
        "device": device if family in {"qsv", "vaapi"} else None,
        "ffmpeg": subprocess.check_output(["ffmpeg", "-version"], text=True).splitlines()[0],
        "passed": True,
        "runs": [],
    }
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp) / "source.mp4"
        subprocess.run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=6",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                str(source),
            ],
            check=True,
        )
        info = await probe("ffprobe", str(source))
        for resolution in (None, 360):
            for n in range(repeats):
                for direct in (bool(n % 2), not bool(n % 2)):
                    row = {"direct": direct, "height": resolution or 720, "iteration": n + 1}
                    try:
                        row.update(await measure(source, info, family, device, resolution, direct))
                    except (RuntimeError, subprocess.SubprocessError) as error:
                        row["error"] = str(error)
                        report["passed"] = False
                    report["runs"].append(row)
                if not report["passed"]:
                    break
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("family", choices=encoding.FAMILIES)
    parser.add_argument("--device", default="/dev/dri/renderD128")
    parser.add_argument("--repeats", type=int, choices=range(1, 11), default=3)
    options = parser.parse_args()
    report = asyncio.run(compare(options.family, options.device, options.repeats))
    print(json.dumps(report, indent=2))
    raise SystemExit(0 if report["passed"] else 1)
