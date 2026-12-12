import asyncio

import pytest

from benchmarks.device_frames import candidate
from reelvault.media import encoding, ops
from reelvault.media.ffmpeg import FFmpegError, RunResult


@pytest.mark.parametrize("system", ["Linux", "Windows"])
def test_qsv_experiment_isolated_from_production(monkeypatch, tmp_path, system):
    monkeypatch.setattr("platform.system", lambda: system)
    info = ops.MediaInfo(width=1280, height=720, video_codec="h264", pix_fmt="yuv420p")
    plan = ops.plan_compress(
        ops.CompressParams(resolution=360),
        (tmp_path / "src.mp4", info),
        tmp_path / "out.mp4",
        tmp_path,
    )
    original = plan.commands[0]
    command = candidate(original, "qsv", "/dev/dri/renderD129", True)
    init = command[command.index("-init_hw_device") + 1]
    assert ("/dev/dri/renderD129" in init) == (system == "Linux")
    assert "scale_qsv=640:360" in command and "h264_qsv" in command
    assert command.index("-hwaccel_output_format") < command.index("-i")
    assert "-init_hw_device" not in original
    calls = []

    async def reject(args, **kwargs):
        calls.append(args)
        if "h264_qsv" in args:
            raise FFmpegError("MFX session unavailable")
        return RunResult(b"", "")

    monkeypatch.setattr(encoding, "run_command", reject)
    runtime = encoding.EncoderRuntime("ffmpeg", {"h264_qsv"}, hardware_scale=True)
    result = asyncio.run(runtime.run(plan.commands, "qsv", compression_source=info))
    assert result["encoder"] == "libx264" and result["fallback"] == "MFX session unavailable"
    assert len(calls) == 2 and "-init_hw_device" not in calls[0]
