import asyncio
from pathlib import Path

import pytest
from starlette.types import Message

from reelvault.original_response import PlaybackFileResponse


@pytest.mark.parametrize("headers", [[], [(b"range", b"bytes=1024-")]])
def test_disconnect_stops_file_response(tmp_path: Path, headers: list[tuple[bytes, bytes]]) -> None:
    path = tmp_path / "movie.mp4"
    path.write_bytes(bytes(16 * PlaybackFileResponse.chunk_size))

    async def run() -> None:
        disconnect = asyncio.Event()
        chunks = 0

        async def receive() -> Message:
            await disconnect.wait()
            return {"type": "http.disconnect"}

        async def send(message: Message) -> None:
            nonlocal chunks
            # Like Uvicorn, silently accept further sends after a seek.
            if message["type"] == "http.response.body":
                chunks += 1
                disconnect.set()
                await asyncio.sleep(0)

        await PlaybackFileResponse(path)(
            {"type": "http", "method": "GET", "headers": headers}, receive, send
        )
        assert chunks == 1

    asyncio.run(run())


def test_disconnect_interrupts_blocked_range_send(tmp_path: Path) -> None:
    path = tmp_path / "movie.mp4"
    path.write_bytes(bytes(4 * PlaybackFileResponse.chunk_size))

    async def run() -> None:
        blocked = asyncio.Event()

        async def receive() -> Message:
            await blocked.wait()
            return {"type": "http.disconnect"}

        async def send(message: Message) -> None:
            if message["type"] == "http.response.body":
                blocked.set()
                await asyncio.Event().wait()

        scope = {"type": "http", "method": "GET", "headers": [(b"range", b"bytes=1-")]}
        await asyncio.wait_for(PlaybackFileResponse(path)(scope, receive, send), timeout=2)
        assert blocked.is_set()

    asyncio.run(run())
