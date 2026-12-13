import asyncio
from pathlib import Path

import pytest
from starlette.types import Message

from reelvault.original_response import (
    MAX_PLAYBACK_TRANSFERS,
    PlaybackFileResponse,
    _playback_transfers,
)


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


def test_third_playback_seek_evicts_the_oldest(tmp_path: Path) -> None:
    path = tmp_path / "movie.mp4"
    path.write_bytes(bytes(8 * PlaybackFileResponse.chunk_size))
    key = str(path)

    async def run() -> None:
        body = [asyncio.Event() for _ in range(3)]
        done = [asyncio.Event() for _ in range(3)]

        async def transfer(index: int, start: int) -> None:
            async def receive() -> Message:
                await done[index].wait()
                return {"type": "http.disconnect"}

            async def send(message: Message) -> None:
                if message["type"] == "http.response.body":
                    body[index].set()
                    await done[index].wait()

            scope = {
                "type": "http",
                "method": "GET",
                "headers": [(b"range", f"bytes={start}-".encode())],
            }
            await PlaybackFileResponse(path)(scope, receive, send)
            done[index].set()

        tasks = [
            asyncio.create_task(transfer(0, 0)),
            asyncio.create_task(transfer(1, PlaybackFileResponse.chunk_size)),
        ]
        await asyncio.wait_for(asyncio.gather(body[0].wait(), body[1].wait()), timeout=2)
        assert len(_playback_transfers[key]) == MAX_PLAYBACK_TRANSFERS

        third = asyncio.create_task(transfer(2, 2 * PlaybackFileResponse.chunk_size))
        await asyncio.wait_for(body[2].wait(), timeout=2)
        await asyncio.wait_for(tasks[0], timeout=2)
        assert not tasks[1].done()
        assert len(_playback_transfers[key]) == MAX_PLAYBACK_TRANSFERS

        done[1].set()
        done[2].set()
        await asyncio.wait_for(asyncio.gather(tasks[1], third), timeout=2)
        assert key not in _playback_transfers

    asyncio.run(run())


def test_downloads_are_not_capped_by_playback_eviction(tmp_path: Path) -> None:
    path = tmp_path / "movie.mp4"
    path.write_bytes(bytes(4 * PlaybackFileResponse.chunk_size))

    async def run() -> None:
        body = [asyncio.Event() for _ in range(3)]
        release = asyncio.Event()

        async def transfer(index: int) -> None:
            async def receive() -> Message:
                await release.wait()
                return {"type": "http.disconnect"}

            async def send(message: Message) -> None:
                if message["type"] == "http.response.body":
                    body[index].set()
                    await release.wait()

            await PlaybackFileResponse(path, filename=path.name)(
                {"type": "http", "method": "GET", "headers": []}, receive, send
            )

        tasks = [asyncio.create_task(transfer(i)) for i in range(3)]
        await asyncio.wait_for(asyncio.gather(*(event.wait() for event in body)), timeout=2)
        assert str(path) not in _playback_transfers
        release.set()
        await asyncio.wait_for(asyncio.gather(*tasks), timeout=2)

    asyncio.run(run())


def test_open_playback_ranges_are_bounded_but_downloads_are_complete(tmp_path, monkeypatch):
    from fastapi import FastAPI
    from fastapi.testclient import TestClient

    monkeypatch.setattr("reelvault.original_response.PLAYBACK_WINDOW", 4)
    path = tmp_path / "test.mp4"
    path.write_bytes(b"0123456789")
    app = FastAPI()

    @app.get("/stream")
    def stream(download: bool = False):
        return PlaybackFileResponse(path, filename=path.name if download else None)

    with TestClient(app) as client:
        headers = {"Range": "bytes=3-"}
        part = client.get("/stream", headers=headers)
        assert part.status_code == 206 and part.content == b"3456"
        assert part.headers["content-range"] == "bytes 3-6/10"
        assert client.get("/stream", headers={"Range": "bytes=7-"}).content == b"789"
        assert client.get("/stream", headers={"Range": "bytes=3-9"}).content == b"3456789"
        assert client.get("/stream?download=true", headers=headers).content == b"3456789"
        assert client.get("/stream", headers={**headers, "If-Range": '"old"'}).status_code == 200
