"""Serve originals: the verified local cache, or a pinned-version S3 Range proxy.

Clients only ever talk to this server; object-store credentials and the private
endpoint never leave it. Callers perform authorization before calling here.
"""

from __future__ import annotations

import contextlib
import re
from collections.abc import AsyncIterator, Generator
from pathlib import Path
from time import perf_counter
from typing import Any

import anyio
from fastapi import Request
from fastapi.responses import FileResponse, Response, StreamingResponse
from starlette.concurrency import iterate_in_threadpool, run_in_threadpool
from starlette.datastructures import Headers, MutableHeaders
from starlette.types import Message, Receive, Scope, Send

from .config import Settings
from .errors import APIError
from .locations import location_of
from .object_types import ObjectRef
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


def _byte_range(header: str | None, size: int) -> tuple[int, int] | None:
    """One satisfiable range, or None for the whole object; multi-range is ignored."""
    if not header:
        return None
    match = RANGE.fullmatch(header.strip())
    if match is None:
        return None
    first, last = match.groups()
    if not first and not last:
        return None
    if not first:
        length = int(last)
        if length == 0:
            raise APIError(416, "请求范围无效", code="range_not_satisfiable")
        return max(0, size - length), size - 1
    start = int(first)
    end = min(int(last), size - 1) if last else size - 1
    if start >= size or end < start:
        raise APIError(416, "请求范围无效", code="range_not_satisfiable")
    return start, end


def _unavailable() -> APIError:
    return APIError(503, "对象存储暂不可用，请稍后重试", code="object_storage_unavailable")


def original_response(
    request: Request,
    settings: Settings,
    rel: str | None,
    local: Path,
    *,
    media_type: str | None = None,
    filename: str | None = None,
    headers: dict[str, str] | None = None,
) -> Response:
    from .object_library import bound_config, cache_valid

    ref: ObjectRef | None = (
        settings.s3_objects.get(rel) if rel and location_of(rel) == "s3" else None
    )
    if ref is None or cache_valid(local, ref):
        if not local.is_file():
            raise APIError(404, "视频文件丢失", code="video_file_missing")
        return PlaybackFileResponse(
            local, media_type=media_type, filename=filename, headers=headers
        )

    from .object_store import ObjectStore, ObjectStoreError

    header = request.headers.get("range")
    span = _byte_range(_playback_range(header) if filename is None else header, ref.size)
    start, end = span or (0, ref.size - 1)
    out: dict[str, str] = {
        "ETag": f'"{ref.sha256}"',
        **(headers or {}),
        "Accept-Ranges": "bytes",
        "Content-Length": str(end - start + 1),
    }
    if filename is not None:
        # Same disposition FileResponse would send.
        out["Content-Disposition"] = FileResponse(local, filename=filename).headers[
            "content-disposition"
        ]
    if span is not None:
        out["Content-Range"] = f"bytes {start}-{end}/{ref.size}"
    status = 206 if span is not None else 200
    if request.method == "HEAD":
        return Response(status_code=status, headers=out, media_type=media_type)
    try:
        assert rel is not None
        config = bound_config(settings, rel.split("/")[1])
        store = ObjectStore(config)
    except (ObjectStoreError, ImportError) as error:
        raise _unavailable() from error
    try:
        body: Any = store.open(ref, start=start, end=end)
    except ObjectStoreError as error:
        store.close()
        raise _unavailable() from error

    def chunks() -> Generator[bytes]:
        # Closing the generator on client disconnect releases the network response.
        try:
            while data := body.read(CHUNK):
                yield data
        finally:
            with contextlib.suppress(Exception):
                body.close()
            store.close()

    async def stream() -> AsyncIterator[bytes]:
        source = chunks()
        try:
            async for data in iterate_in_threadpool(source):
                yield data
        finally:
            await run_in_threadpool(source.close)

    return StreamingResponse(stream(), status_code=status, headers=out, media_type=media_type)


def local_original(settings: Settings, rel: str) -> Path:
    """The original as a readable local file, for request-time ffmpeg readers.

    Archived S3 originals without a verified local copy are not fetched inside a
    request: the client is told to fetch one through the controllable job.
    """
    from .library import abs_path
    from .object_library import cache_valid

    path = abs_path(settings, rel)
    ref = settings.s3_objects.get(rel) if location_of(rel) == "s3" else None
    if ref is not None and not cache_valid(path, ref):
        raise APIError(
            409,
            "原视频保存在对象存储中，请先在视频详情下载本地副本",
            code="original_not_cached",
        )
    return path
