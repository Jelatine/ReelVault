"""Run from backend after make native. Input files are opened read-only."""

import argparse
import asyncio
import json
import math
import platform
import random
import secrets
import socket
import tempfile
from pathlib import Path
from time import perf_counter

import httpx
import uvicorn

from reelvault.config import Settings
from reelvault.main import create_app
from reelvault.playback_metrics import registry


def summary(times):
    assert times
    return {
        "samples": len(times),
        "p95_ms": round(sorted(times)[math.ceil(0.95 * len(times)) - 1], 3),
        "max_ms": round(max(times), 3),
    }


def elapsed(start):
    return (perf_counter() - start) * 1000


def metric(name):
    return registry.get_sample_value("reelvault_stream_" + name, {"server": "rust"}) or 0


async def ranges(url, origin, size, count):
    rng = random.Random(42)
    first_byte = []
    released = []
    cancelled = metric("cleanup_seconds_count")
    async with httpx.AsyncClient(trust_env=False, headers={"Origin": origin}) as client:
        for _ in range(count):
            offset = rng.randrange(size - 8 * 1024**2)
            previous = metric("cleanup_seconds_count")
            start = perf_counter()
            async with client.stream("GET", url, headers={"Range": f"bytes={offset}-"}) as r:
                assert r.status_code == 206
                assert r.headers["content-range"].startswith(f"bytes {offset}-")
                assert await anext(r.aiter_raw())
                first_byte.append(elapsed(start))
                # Give the event reader a chance to see the transfer before aborting.
                async with asyncio.timeout(5):
                    while not metric("active") and metric("cleanup_seconds_count") == previous:
                        await asyncio.sleep(0.001)
                stop = perf_counter()
            async with asyncio.timeout(5):
                while metric("active"):
                    await asyncio.sleep(0.001)
            released.append(elapsed(stop))
    return {
        "range_first_body": summary(first_byte),
        "abort_to_idle": summary(released),
        "cancelled": int(metric("cleanup_seconds_count") - cancelled),
        "active_after": int(metric("active")),
    }


async def browser(url, origin, count):
    script = Path(__file__).resolve().parents[2] / "frontend/scripts/seek-benchmark.mjs"
    proc = await asyncio.create_subprocess_exec(
        "node",
        str(script),
        origin,
        str(count),
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )
    output, _ = await proc.communicate(url.encode())
    if proc.returncode:
        raise RuntimeError("Chromium seek benchmark failed")
    samples = json.loads(output)
    offsets = samples["offsets"]
    return {
        **summary(samples["times"]),
        "duration_s": samples["duration"],
        "requests": len(offsets),
        "unique_offsets": len(set(offsets)),
        "max_offset": max(offsets),
    }


async def measure(app, client, origin, path, args):
    url = await app.state.media_server.issue(path.resolve(), "video/mp4", origin)
    if not url:
        raise RuntimeError("Cannot open video. Check path and run make native.")
    times = []
    done = asyncio.Event()

    async def api():
        while not done.is_set():
            start = perf_counter()
            (await client.get("/api/folders")).raise_for_status()
            times.append(elapsed(start))
            await asyncio.sleep(0.01)

    size = path.stat().st_size
    probe = asyncio.create_task(api())
    try:
        report = await ranges(url, origin, size, args.count)
        if args.browser:
            report["chromium_seeked"] = await browser(url, origin, args.count)
            start = perf_counter()
            async with asyncio.timeout(5):
                while metric("active"):
                    await asyncio.sleep(0.001)
            report["browser_close_to_idle_ms"] = round(elapsed(start), 3)
            report["active_after"] = int(metric("active"))
    finally:
        done.set()
        await probe
    report.update(bytes=size, api=summary(times), platform=platform.platform())
    report["targets_passed"] = (
        report["range_first_body"]["p95_ms"] < 20
        and report["api"]["p95_ms"] < 100
        and report["abort_to_idle"]["max_ms"] < 100
        and report.get("browser_close_to_idle_ms", 0) < 100
        and report["active_after"] == 0
        and report["cancelled"] == args.count
    )
    print(json.dumps(report), flush=True)


async def run(args, root):
    password = secrets.token_hex(16)
    settings = Settings(
        data_dir=root,
        admin_user="benchmark",
        admin_password=password,
        update_check=False,
        integrity_check=False,
        encoder="software",
    )
    app = create_app(settings)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        origin = f"http://127.0.0.1:{sock.getsockname()[1]}"
        server = uvicorn.Server(uvicorn.Config(app, log_level="warning", access_log=False))
        task = asyncio.create_task(server.serve(sockets=[sock]))
        try:
            while not server.started:
                if task.done():
                    raise RuntimeError("Benchmark server failed to start")
                await asyncio.sleep(0.01)
            async with httpx.AsyncClient(
                base_url=origin, headers={"X-Requested-With": "ReelVault"}, trust_env=False
            ) as client:
                login = await client.post(
                    "/api/auth/login", json={"username": "benchmark", "password": password}
                )
                login.raise_for_status()
                for path in args.paths:
                    await measure(app, client, origin, path, args)
        finally:
            server.should_exit = True
            await task


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", type=Path, nargs="+")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--browser", action="store_true")
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(parser.parse_args(), Path(tmp)))
