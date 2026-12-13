"""Lazy, capability-protected Rust subprocess. The pipe is its only control channel."""

from __future__ import annotations

import asyncio
import contextlib
import hmac
import json
import logging
import secrets
import sys
from pathlib import Path

from starlette.datastructures import URL

from .playback_metrics import active, cancel, first_chunk, media_io, transfer_time

log = logging.getLogger(__name__)


class MediaServer:
    def __init__(self, bind: str = "127.0.0.1:0") -> None:
        self.bind = bind
        self.lock = asyncio.Lock()
        self.process: asyncio.subprocess.Process | None = None
        self.port = 0
        self.reader: asyncio.Task[None] | None = None
        self.secret = secrets.token_bytes(32)

    async def _metrics(self, stream: asyncio.StreamReader) -> None:
        gauge = active.labels("rust")
        current = 0
        try:
            async for line in stream:
                if line == b"start\n":
                    current += 1
                    gauge.inc()
                elif line.startswith(b"timing "):
                    _, first, io, elapsed = line.split()
                    first_chunk.observe(float(first))
                    media_io.observe(float(io))
                    transfer_time.observe(float(elapsed))
                elif line == b"done\n" or line.startswith(b"cancel "):
                    current -= 1
                    gauge.dec()
                    if line.startswith(b"cancel "):
                        cancel.labels("rust").observe(float(line.split()[1]))
                else:
                    log.warning("本地媒体进程：%s", line.decode(errors="replace").strip())
        finally:
            gauge.dec(current)

    async def _start(self) -> None:
        self.process = await asyncio.create_subprocess_exec(
            sys.executable,
            "-c",
            "import sys, reelvault_native as n; n.serve_media(sys.argv[1])",
            self.bind,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        assert self.process.stderr
        self.reader = asyncio.create_task(self._metrics(self.process.stderr))
        assert self.process.stdout
        self.port = int(await self.process.stdout.readline())
        log.info("本地媒体服务已就绪：%s:%d", self.bind.rsplit(":", 1)[0], self.port)

    async def stop(self) -> None:
        proc, self.process = self.process, None
        if proc:
            if proc.stdin:
                proc.stdin.close()
            if proc.returncode is None:
                with contextlib.suppress(ProcessLookupError):
                    proc.kill()
            # A kernel read on a detached drive can outlive kill(). Keep the
            # control lock bounded so a new session can still fall back.
            reader, self.reader = self.reader, None
            try:
                async with asyncio.timeout(0.5):
                    await proc.wait()
                    if reader:
                        await reader
            except TimeoutError:
                if reader:
                    reader.cancel()
                log.warning("本地媒体进程未能及时退出")

    async def issue(self, path: Path, mime: str, origin: str) -> str | None:
        try:
            import reelvault_native

            if not hasattr(reelvault_native, "serve_media"):
                log.info(
                    "使用标准流媒体回退：当前 reelvault_native 缺少 serve_media"
                    "（多半是旧构建，请重新编译 native 扩展）"
                )
                return None
        except (ImportError, OSError) as exc:
            log.info("使用标准流媒体回退：无法导入 reelvault_native（%s）", exc)
            return None
        # Bound queueing as well as startup. Never reuse a pipe after a lost ack.
        try:
            async with asyncio.timeout(1.5):
                async with self.lock:
                    try:
                        if not self.process or self.process.returncode is not None:
                            await self._start()
                        proc = self.process
                        assert proc and proc.stdin and proc.stdout
                        grant = {"path": str(path), "origin": origin, "mime": mime}
                        token = hmac.digest(
                            self.secret,
                            secrets.token_bytes(32) + json.dumps(grant).encode(),
                            "sha256",
                        ).hex()
                        proc.stdin.write(json.dumps(dict(grant, token=token)).encode() + b"\n")
                        await proc.stdin.drain()
                        reply = await proc.stdout.readline()
                        if reply == b"false\n":
                            log.info("使用标准流媒体回退：本地媒体进程拒绝打开 %s", path)
                            return None
                        if reply != b"true\n":
                            raise OSError("media process unavailable")
                        if origin.startswith("https://"):
                            return f"/_media/{token}"
                        if self.bind.startswith("0.0.0.0:"):
                            return str(URL(origin).replace(port=self.port, path=f"/{token}"))
                        return f"http://127.0.0.1:{self.port}/{token}"
                    except (asyncio.CancelledError, OSError, ValueError):
                        await self.stop()
                        raise
        except TimeoutError:
            log.warning("使用标准流媒体回退：本地媒体授权超时")
            # Only the lock owner can lose an ack and stop the worker above.
            return None
        except (OSError, ValueError, NotImplementedError) as exc:
            log.warning("使用标准流媒体回退：%s", exc)
            return None
