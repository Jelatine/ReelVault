from __future__ import annotations

import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Event

import pytest
from fastapi.testclient import TestClient

from reelvault.config import Settings
from reelvault.media import chapters, derive, ops

from .conftest import upload_ready, wait_job, wait_ready


def test_ingest_skips_cover(
    client: TestClient, settings: Settings, samples: dict[str, Path]
) -> None:
    video = upload_ready(client, samples["a"])
    assert video["poster_url"] is None
    assert "auto_cover_time" not in video["media"]
    assert not (settings.derived_dir / video["id"] / derive.POSTER).exists()


def test_cover_times_follow_the_edit_timeline() -> None:
    trim = ops.TrimParams(segments=[ops.Segment(start=1, end=2), ops.Segment(start=3, end=5)])
    assert chapters.map_time(trim, 3.5, [6]) == pytest.approx(1.5)
    assert chapters.map_time(trim, 2.5, [6]) is None  # that moment was cut out
    assert chapters.map_time(ops.SpeedParams(factor=2), 4, [6]) == pytest.approx(2)
    assert chapters.map_time(ops.RotateParams(angle=90), 4, [6]) == 4
    merge = ops.MergeParams(video_ids=["a", "b"])
    assert chapters.map_time(merge, 1, [3, 2]) == 1


def edit_result(client: TestClient, video_id: str, edit: dict, output: dict | None = None) -> dict:
    r = client.post(f"/api/videos/{video_id}/edit", json={"edit": edit, "output": output or {}})
    assert r.status_code == 200, r.text
    job = wait_job(client, r.json()["id"])
    assert job["status"] == "succeeded", job["error"]
    return wait_ready(client, job["result_video_id"])


def test_edits_keep_an_uploaded_cover_image(
    client: TestClient, settings: Settings, samples: dict[str, Path], tmp_path: Path
) -> None:
    video = upload_ready(client, samples["a"])
    image = tmp_path / "cover.png"
    subprocess.run(
        ["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=red:s=64x48", "-frames:v", "1"]
        + [str(image)],
        check=True,
    )
    r = client.post(f"/api/videos/{video['id']}/cover/upload", files={"file": image.open("rb")})
    assert r.status_code == 200, r.text
    assert r.json()["stream_url"] == video["stream_url"]
    assert r.json()["poster_url"] != video["poster_url"]
    edited = edit_result(client, video["id"], {"op": "trim", "segments": [{"start": 1, "end": 3}]})
    poster = (settings.derived_dir / edited["id"] / derive.POSTER).read_bytes()
    assert poster == (settings.derived_dir / video["id"] / derive.POSTER).read_bytes()
    assert edited["media"]["custom_cover"] is True


def test_edits_keep_a_chosen_cover_frame(
    client: TestClient, samples: dict[str, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    video = upload_ready(client, samples["a"])
    monkeypatch.setattr("reelvault.api.videos.probe", lambda *_: pytest.fail("unexpected reprobe"))
    r = client.post(f"/api/videos/{video['id']}/cover", json={"time": 3})
    assert r.status_code == 200
    assert r.json()["stream_url"] == video["stream_url"]
    assert r.json()["poster_url"] != video["poster_url"]
    trim = {"op": "trim", "segments": [{"start": 1, "end": 4}]}
    assert edit_result(client, video["id"], trim)["cover_time"] == pytest.approx(2)
    # The frame is gone after this cut, so the new video has no cover.
    cut = {"op": "trim", "segments": [{"start": 0, "end": 2}]}
    cut_video = edit_result(client, video["id"], cut)
    assert cut_video["cover_time"] is None and cut_video["poster_url"] is None
    replaced = edit_result(client, video["id"], trim, {"mode": "replace"})
    assert replaced["id"] == video["id"] and replaced["cover_time"] == pytest.approx(2)


def test_cover_timeout_preserves_poster(
    client: TestClient, samples: dict[str, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    video = upload_ready(client, samples["a"])
    video = client.post(f"/api/videos/{video['id']}/cover", json={"time": 0}).json()
    old = client.get(video["poster_url"]).content

    async def stalled(ffmpeg, src, info, out, time):
        out.write_bytes(b"partial")
        raise TimeoutError

    monkeypatch.setattr(derive, "extract_frame", stalled)
    endpoint = f"/api/videos/{video['id']}"
    assert client.post(f"{endpoint}/cover", json={"time": 1}).status_code == 504
    assert client.get(endpoint).json()["poster_url"] == video["poster_url"]
    assert client.get(video["poster_url"]).content == old


def test_second_cover_write_does_not_block_requests(
    client: TestClient, samples: dict[str, Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    video = upload_ready(client, samples["a"])
    endpoint = f"/api/videos/{video['id']}"
    first = client.post(f"{endpoint}/cover", json={"time": 1}).json()
    image = client.get(first["poster_url"]).content
    writing, release = Event(), Event()
    replace = Path.replace

    def slow_replace(path, target):
        if target.name == derive.POSTER:
            writing.set()
            assert release.wait(8)
        return replace(path, target)

    monkeypatch.setattr(Path, "replace", slow_replace)
    with ThreadPoolExecutor(max_workers=2) as pool:
        second = pool.submit(
            client.post, f"{endpoint}/cover/upload?time=2", files={"file": ("frame.jpg", image)}
        )
        try:
            assert writing.wait(5)
            current = pool.submit(client.get, endpoint).result(timeout=2).json()
            assert current["poster_url"] == first["poster_url"]
        finally:
            release.set()
        updated = second.result(timeout=5).json()
    assert updated["cover_time"] == 2
    assert updated["poster_url"] != first["poster_url"]
    assert updated["stream_url"] == first["stream_url"]


def test_stalled_poster_and_cover_setup_time_out(client, monkeypatch, samples):
    from reelvault.api import videos

    video = upload_ready(client, samples["a"])
    endpoint = f"/api/videos/{video['id']}"
    release = Event()
    read = Path.read_bytes

    def slow_read(path):
        if path.name == derive.POSTER:
            release.wait(5)
        return read(path)

    def slow_dir(*args):
        release.wait(5)
        return Path(".")

    monkeypatch.setattr(videos, "_COVER_IO_TIMEOUT", 0.15)
    monkeypatch.setattr(Path, "read_bytes", slow_read)
    monkeypatch.setattr(videos, "derived_dir", slow_dir)
    try:
        assert client.get(f"{endpoint}/poster.jpg").status_code == 504
        assert client.post(f"{endpoint}/cover", json={"time": 1}).status_code == 504
        assert client.get(endpoint).json()["poster_url"] is None
    finally:
        release.set()
