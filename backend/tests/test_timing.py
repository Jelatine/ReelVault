import asyncio
import os
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from reelvault.config import Settings
from reelvault.media import timing

from .conftest import make_video, upload_ready
from .test_edit import result_video, run_edit


def test_parse_variable_frames_and_stream_start() -> None:
    data = {
        "format": {"start_time": "5"},
        "frames": [
            {"best_effort_timestamp_time": "5.0", "key_frame": 1},
            {"best_effort_timestamp_time": "5.04", "key_frame": 0},
            {"best_effort_timestamp_time": "5.13", "key_frame": 1},
            {"best_effort_timestamp_time": "5.04", "key_frame": 0},
            {"best_effort_timestamp_time": "4.0", "key_frame": 1},
        ],
    }
    assert timing.parse_timing(data) == {"frames": [0, 0.04, 0.13], "keyframes": [0, 0.13]}
    assert timing.snap_cut(0.1, 0.5, [0, 0.13, 0.8], 1) == (0, 0.8)
    assert timing.snap_cut(0.13, 0.8, [0, 0.13, 0.8], 1) == (0.13, 0.8)
    assert timing.snap_cut(0.8, 1, [0, 0.13, 0.8], 1) == (0.8, 1)


def test_timing_cache_invalidates_on_source_change(
    client: TestClient,
    settings: Settings,
    samples: dict[str, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    video = upload_ready(client, samples["a"])
    url = f"/api/videos/{video['id']}/timing"
    first = client.get(url)
    assert first.status_code == 200, first.text
    frames = first.json()
    assert len(frames["frames"]) == 100
    assert frames["frames"][:3] == [0, 0.04, 0.08]
    assert frames["keyframes"] == [0, 1, 2, 3]
    assert (settings.derived_dir / video["id"] / "timing.json").exists()
    calls = []
    original = timing.run_command

    async def spy(args: list[str], **kwargs: Any):
        calls.append(args)
        return await original(args, **kwargs)

    monkeypatch.setattr(timing, "run_command", spy)
    assert client.get(url).json() == frames
    assert (
        client.get(url, params={"keyframes_only": True}).json()["keyframes"] == frames["keyframes"]
    )
    monkeypatch.setattr(timing, "_recent", None)
    window = client.get(url, params={"window_start": 0})
    assert window.json() == {**frames, "offset": 0, "total": 100}
    assert client.get(url, params={"window_start": -1}).status_code == 422
    assert calls == []
    source = next(settings.library_dir.glob(f"{video['id']}.*"))
    stat = source.stat()
    os.utime(source, ns=(stat.st_atime_ns, stat.st_mtime_ns + 1_000_000))
    assert client.get(url).json() == frames
    assert len(calls) == 1
    client.delete(f"/api/videos/{video['id']}")
    assert client.get(url).status_code == 404


def test_actual_vfr_timestamps(client: TestClient, tmp_path: Path) -> None:
    sample = make_video(
        tmp_path / "vfr.mp4",
        duration=1,
        audio=False,
        extra=["-vf", "select='not(mod(n,3))+not(mod(n,5))'", "-fps_mode", "vfr"],
    )
    video = upload_ready(client, sample)
    result = client.get(f"/api/videos/{video['id']}/timing").json()
    differences = {
        round(b - a, 6) for a, b in zip(result["frames"], result["frames"][1:], strict=False)
    }
    assert len(differences) > 1
    assert result["frames"][:3] == [0, 0.12, 0.2]


def test_fast_trim_records_and_uses_actual_keyframe_cuts(
    client: TestClient, samples: dict[str, Path]
) -> None:
    video = upload_ready(client, samples["a"])
    job = run_edit(
        client,
        video["id"],
        {"op": "trim", "mode": "fast", "segments": [{"start": 1.3, "end": 2.2}]},
    )
    assert job["params"]["requested_edit"]["segments"] == [{"start": 1.3, "end": 2.2}]
    assert job["params"]["edit"]["segments"] == [{"start": 1, "end": 3}]
    output = result_video(client, job)
    assert 1.9 < output["duration"] < 2.3


def test_window_preserves_global_position_and_neighbours() -> None:
    index = {"frames": [float(i) for i in range(180)], "keyframes": [0.0, 90.0]}
    window = timing.timing_window(index, 60)
    assert window == {
        "frames": index["frames"][58:123],
        "offset": 58,
        "total": 180,
        "keyframes": [0, 90],
    }
    assert timing.timing_window(index, 180)["frames"] == [178, 179]


def test_concurrent_windows_share_probe(
    settings: Settings, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = make_video(tmp_path / "video.mp4", duration=1)
    original = timing.run_command
    calls = 0

    async def spy(args: list[str], **kwargs: Any):
        nonlocal calls
        calls += 1
        return await original(args, **kwargs)

    monkeypatch.setattr(timing, "run_command", spy)

    async def scenario() -> None:
        first, second = await asyncio.gather(
            *(timing.timing_index(settings, "shared", source, 0) for _ in range(2))
        )
        assert first == second
        assert calls == 1
        (settings.derived_dir / "shared" / "timing.json").write_text("{")
        assert await timing.timing_index(settings, "shared", source, 0) == first
        assert calls == 2

    asyncio.run(scenario())


def test_changed_source_and_canceled_job_do_not_publish(
    settings: Settings, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from reelvault.media.ffmpeg import Canceled, ProcessHandle

    source = make_video(tmp_path / "video.mp4", duration=1)
    original = timing.run_command

    async def replace(args: list[str], **kwargs: Any):
        result = await original(args, **kwargs)
        source.write_bytes(b"replacement")
        return result

    monkeypatch.setattr(timing, "run_command", replace)
    with pytest.raises(Canceled):
        asyncio.run(
            timing.timing_index(settings, "changed", source, 0, handle=ProcessHandle(canceled=True))
        )
    with pytest.raises(RuntimeError, match="视频文件已变化"):
        asyncio.run(timing.timing_index(settings, "changed", source, 0))
    assert not list((settings.derived_dir / "changed").iterdir())


def test_packed_window_skips_json_and_recovers_truncation(
    client: TestClient,
    settings: Settings,
    samples: dict[str, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(timing, "PACK_THRESHOLD", 20)
    video = upload_ready(client, samples["a"])
    url = f"/api/videos/{video['id']}/timing"
    full = client.get(url).json()
    assert client.get(url, params={"fields": "keys"}).json() == {"keyframes": full["keyframes"]}
    params = {"fields": "frames", "window_start": 0}
    expected = {**full, "keyframes": [], "total": 100, "offset": 0}
    with monkeypatch.context() as patch:
        patch.setattr(timing, "_cached", lambda *a: pytest.fail("unexpected JSON read"))
        assert client.get(url, params=params).json() == expected
    packed = settings.derived_dir / video["id"] / "timing.frames"
    size = packed.stat().st_size
    packed.write_bytes(packed.read_bytes()[:-8])
    assert client.get(url, params=params).json() == expected
    assert packed.stat().st_size == size


def test_dense_keyframes_window_budget(tmp_path: Path) -> None:
    import json

    source = tmp_path / "src"
    source.touch()
    path = tmp_path / "timing.json"
    path.write_bytes(b"{}")
    signature = timing._signature(source, 0)
    frames = [i / 60 for i in range(432000)]
    timing._pack(path, signature, frames)
    result = timing._read_window(path, signature, 3600)
    assert result and result["frames"] == frames[215998:219603]
    assert result["total"] == 432000 and result["offset"] == 215998
    assert len(json.dumps(result)) < 65536
    source.write_bytes(b"replacement")
    assert timing._read_window(path, timing._signature(source, 0), 3600) is None


def test_timing_python_fallback_and_unusual_precision(monkeypatch: pytest.MonkeyPatch) -> None:
    raw = b'{"frames":[{"key_frame":1,"best_effort_timestamp_time":"0.12345678"}]}'
    expected = {"frames": [0.123457], "keyframes": [0.123457]}
    assert timing.decode_timing(raw) == expected
    monkeypatch.setattr(timing, "reelvault_native", None)
    assert timing.decode_timing(raw) == expected


def test_native_timing_matches_python() -> None:
    import json
    import random

    native = pytest.importorskip("reelvault_native")
    rng = random.Random(42)
    frames = [
        {
            "key_frame": i % 3 == 0 and 1 or 0,
            "best_effort_timestamp_time": f"{rng.randint(-25, 500) / 30:.6f}",
        }
        for i in range(3000)
    ]
    for start in ("-0.500000", "0", "3.123456"):
        sample = {"format": {"start_time": start}, "frames": [{}, *frames]}
        a, b = native.parse_timing(json.dumps(sample).encode())
        assert timing.parse_timing(sample) == {"frames": a, "keyframes": b}
    with pytest.raises(ValueError):
        native.parse_timing(b'{"frames":[{"best_effort_timestamp_time":"0.12345678"}]}')


def test_rust_timing_logs(caplog: pytest.LogCaptureFixture) -> None:
    pytest.importorskip("reelvault_native")
    caplog.set_level("INFO", logger=timing.__name__)
    timing.log_timing_backend()
    timing.decode_timing(b'{"frames":[{"key_frame":1,"best_effort_timestamp_time":"1"}]}')
    timing.decode_timing(b'{"frames":[{"best_effort_timestamp_time":"0.12345678"}]}')
    assert "Rust timing parser enabled" in caplog.text
    assert "frames=1 keyframes=1 elapsed_ms=" in caplog.text
    assert "falling back to Python (unsupported FFprobe frame timestamp)" in caplog.text
    assert "0.12345678" not in caplog.text


def test_timing_releases_db_before_media_io(
    client: TestClient,
    settings: Settings,
    samples: dict[str, Path],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from reelvault.api import videos

    video_id = upload_ready(client, samples["a"])["id"]
    with client.app.state.sessionmaker() as db:

        async def read_index(*args: object, **kwargs: object) -> dict[str, list[float]]:
            assert not db.in_transaction()
            return {"keyframes": [0.0]}

        monkeypatch.setattr(videos, "timing_index", read_index)
        result = asyncio.run(videos.video_timing(video_id, fields="keys", db=db, settings=settings))
        assert result == {"keyframes": [0.0]}
