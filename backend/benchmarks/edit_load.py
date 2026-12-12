"""Run from backend with python -m benchmarks.edit_load. Uses only temporary media."""

import json
import platform
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from fastapi.testclient import TestClient

from reelvault.config import Settings
from reelvault.main import create_app
from tests.conftest import (
    HEADERS,
    PASSWORD,
    USER,
    login,
    upload,
    upload_ready,
    wait_job,
    wait_ready,
)


def measure(client, urls, rounds):
    timings = {key: [] for key in urls}
    for _ in range(rounds):
        for key, url in urls.items():
            start = time.perf_counter()
            response = client.get(url)
            timings[key].append(round((time.perf_counter() - start) * 1000, 3))
            response.raise_for_status()
    return timings


def compare(root: Path):
    source = root / "source.mp4"
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=30:duration=12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "240",
            str(source),
        ],
        check=True,
    )
    incoming = root / "incoming"
    incoming.mkdir()
    for n in range(500):
        (incoming / f"{n}.txt").touch()
    settings = Settings(
        data_dir=root / "data",
        static_dir=root / "static",
        workers=4,
        admin_user=USER,
        admin_password=PASSWORD,
        update_check=False,
        import_dir=incoming,
        encoder="software",
        integrity_check=False,
    )
    with TestClient(create_app(settings), headers=HEADERS) as client:
        login(client)
        vid, other = [upload_ready(client, source, chunk=2**22)["id"] for _ in range(2)]
        base = f"/api/videos/{vid}"
        urls = {"list": "/api/videos", "detail": base, "window": base + "/timing?window_start=0"}
        results = []
        for active in (False, True, True, False):
            settings.edit_priority = active
            client.portal.call(client.app.state.jobs.wait_idle)
            cache = settings.derived_dir / vid / "timing.json"
            cache.unlink(missing_ok=True)
            cold = measure(client, {"window": urls["window"]}, 1)
            idle = measure(client, urls, 10)
            cache.unlink()
            start = time.perf_counter()
            job = client.post(base + "/edit", json={"edit": {"op": "compress", "preset": "medium"}})
            job.raise_for_status()
            jid = job.json()["id"]
            while client.get("/api/jobs/" + jid).json()["status"] == "queued":
                if time.perf_counter() - start > 15:
                    raise TimeoutError("edit not started")
                time.sleep(0.01)
            assert client.app.state.jobs.exporting == active
            watcher = client.app.state.importer
            watcher.interval = 0.1
            watcher.configure(True, 2)
            check = client.post(f"/api/videos/{other}/integrity")
            check.raise_for_status()
            preview = upload(client, source, chunk=2**22)
            busy_cold = measure(client, {"window": urls["window"]}, 1)
            busy = measure(client, urls, 15)
            assert client.get("/api/jobs/" + jid).json()["status"] == "running"
            done = wait_job(client, jid)
            assert done["status"] == "succeeded", done
            elapsed = time.perf_counter() - start
            watcher.configure(False, 2)
            assert wait_job(client, check.json()["id"])["status"] == "succeeded"
            wait_ready(client, preview["id"])
            wait_ready(client, done["result_video_id"])
            row = dict(
                priority=active,
                export_s=elapsed,
                idle_cold=cold,
                idle=idle,
                busy_cold=busy_cold,
                busy=busy,
            )
            results.append(row)
            print(
                active,
                elapsed,
                {k: statistics.median(v) for k, v in busy.items()},
                file=sys.stderr,
                flush=True,
            )
        return results


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        results = compare(Path(directory))
        report = {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "ffmpeg": subprocess.check_output(["ffmpeg", "-version"], text=True).splitlines()[0],
            "runs": results,
        }
        print(json.dumps(report))
