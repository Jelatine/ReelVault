from __future__ import annotations

import re
from pathlib import Path
from time import perf_counter

import anyio
from fastapi.responses import FileResponse, Response
from starlette.datastructures import Headers, MutableHeaders
from starlette.types import Message, Receive, Scope, Send

from .config import Settings
from .errors import APIError
from .playback_metrics import cancel

CHUNK = 1024 * 1024
PLAYBACK_WINDOW = 8 * CHUNK  # Match the local Rust server.
RANGE = re.compile(r"bytes=(\d*)-(\d*)")


def _playback_range(header: str | None) -> str | None:
    # Limit abandoned reads for browser seeks. Explicit spans and suffixes
    # must remain intact, including probes for metadata at the end of a file.
    if header and (match := re.fullmatch(r"bytes=([0-9]{1,20})-", header.strip())):
        start = int(match[1])
        return f"bytes={start}-{start + PLAYBACK_WINDOW - 1}"
    return header


class _PlaybackDisconnected(Exception):
    pass


class PlaybackFileResponse(FileResponse):
    """Keep Starlette's range handling but stop reading abandoned seeks."""

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if self.filename is None:
            original = Headers(scope=scope).get("range")
            bounded = _playback_range(original)
            if bounded and bounded != original:
                scope = dict(scope)
                MutableHeaders(scope=scope)["range"] = bounded

        disconnected: float | None = None
        sending: anyio.CancelScope | None = None

        async def watch_disconnect() -> None:
            nonlocal disconnected
            while (await receive())["type"] != "http.disconnect":
                pass
            disconnected = perf_counter()
            if sending is not None:
                sending.cancel()

        async def send_chunk(message: Message) -> None:
            # Uvicorn can silently discard sends after disconnect. Unwind at a
            # chunk boundary so the async file context can still await close().
            nonlocal sending
            if disconnected:
                raise _PlaybackDisconnected
            # A slow socket can be waiting for write capacity when the seek
            # is abandoned. Cancel only send(), leaving file cleanup unshielded.
            with anyio.CancelScope() as sending:
                try:
                    await send(message)
                finally:
                    sending = None
            if disconnected:
                raise _PlaybackDisconnected

        async with anyio.create_task_group() as tasks:
            tasks.start_soon(watch_disconnect)
            try:
                await super().__call__(scope, receive, send_chunk)
            except _PlaybackDisconnected:
                pass
            finally:
                tasks.cancel_scope.cancel()
        if disconnected is not None:
            cancel.labels("fastapi").observe(perf_counter() - disconnected)


def original_response(
    local: Path,
    *,
    media_type: str | None = None,
    filename: str | None = None,
    headers: dict[str, str] | None = None,
) -> Response:
    if not local.is_file():
        raise APIError(404, "视频文件丢失", code="video_file_missing")
    return PlaybackFileResponse(local, media_type=media_type, filename=filename, headers=headers)


def local_original(settings: Settings, rel: str) -> Path:
    from .library import abs_path

    return abs_path(settings, rel)
