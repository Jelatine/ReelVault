import asyncio

import httpx
import pytest

from reelvault.media_server import MediaServer

native = pytest.importorskip("reelvault_native")
pytestmark = pytest.mark.skipif(not hasattr(native, "serve_media"), reason="run make native")
ORIGIN = "http://localhost:34123"


def test_loopback_grants(tmp_path):
    path = tmp_path / "movie.mp4"
    path.write_bytes(b"movie")

    async def run():
        server = MediaServer()
        try:
            assert await server.issue(tmp_path / "missing", "video/mp4", ORIGIN) is None
            url = await server.issue(path, "video/mp4", ORIGIN)
            assert url and url.startswith("http://127.0.0.1:")
            async with httpx.AsyncClient(trust_env=False) as client:
                assert (await client.get(url)).status_code == 403
                client.headers["Origin"] = ORIGIN
                assert (await client.get(url + "x")).status_code == 403
                response = await client.get(url)
                assert response.content == b"movie"
                for value, expected in [("0-0", b"m"), ("2-", b"vie"), ("-2", b"ie")]:
                    part = await client.get(url, headers={"Range": "bytes=" + value})
                    assert part.status_code == 206 and part.content == expected
                head = await client.head(url, headers={"Range": "bytes=1-2"})
                assert head.headers["Content-Range"] == "bytes 1-2/5" and not head.content
                bad = await client.get(url, headers={"Range": "bytes=5-"})
                assert bad.status_code == 416 and bad.headers["Content-Range"] == "bytes */5"
                assert response.headers["Access-Control-Allow-Origin"] == ORIGIN
        finally:
            await server.stop()

    asyncio.run(run())


def test_new_seek_interrupts_oldest_blocked_response(tmp_path):
    path = tmp_path / "large.mp4"
    with path.open("wb") as f:
        f.truncate(128 * 1024**2)

    async def run():
        server = MediaServer()
        connections = []
        try:
            url = await server.issue(path, "video/mp4", ORIGIN)
            token = url.split("/")[-1]
            for _ in range(3):
                reader, writer = await asyncio.open_connection("127.0.0.1", server.port)
                connections.append((reader, writer))
                writer.write(f"GET /{token} HTTP/1.1\r\nOrigin: {ORIGIN}\r\n\r\n".encode())
                assert b"200 OK" in await reader.readuntil(b"\r\n\r\n")
                assert await reader.read(1)
            body = await asyncio.wait_for(connections[0][0].read(), 2)
            assert len(body) < path.stat().st_size - 1
            async with httpx.AsyncClient(trust_env=False) as client:
                part = await client.get(url, headers={"Origin": ORIGIN, "Range": "bytes=123-"})
                assert len(part.content) == 8 * 1024**2
        finally:
            for _, writer in connections:
                writer.close()
            await server.stop()

    asyncio.run(run())


def test_local_stream_authorization_and_fallback(settings, samples, caplog):
    import logging

    from fastapi.testclient import TestClient

    from reelvault.main import create_app

    from .conftest import HEADERS, login, upload_ready

    app = create_app(settings)
    with TestClient(app, base_url=ORIGIN, client=("127.0.0.1", 1234), headers=HEADERS) as client:
        endpoint = "/api/videos/test/local-stream"
        assert client.post(endpoint, headers={"Origin": ORIGIN}).status_code == 401
        login(client)
        video = upload_ready(client, samples["a"])
        endpoint = f"/api/videos/{video['id']}/local-stream"
        with caplog.at_level(logging.INFO, logger="reelvault.api.videos"):
            for headers in [{}, {"Origin": ORIGIN, "Forwarded": "x"}, {"Origin": "http://other"}]:
                assert client.post(endpoint, headers=headers).json() == {"url": None}
        text = "\n".join(record.getMessage() for record in caplog.records)
        assert "使用标准流媒体回退" in text
        assert "缺少 Origin" in text
        assert "反向代理" in text
        assert "与页面地址" in text
        headers = {"Origin": ORIGIN}
        url = client.post(endpoint, headers=headers).json()["url"]
        assert httpx.get(url, headers=headers, trust_env=False).content == samples["a"].read_bytes()
        caplog.clear()
        with caplog.at_level(logging.INFO, logger="reelvault.api.videos"):
            settings.local_media = False
            assert client.post(endpoint, headers=headers).json() == {"url": None}
        assert any(
            "已关闭 REELVAULT_LOCAL_MEDIA" in record.getMessage() for record in caplog.records
        )
        assert client.get(video["stream_url"]).status_code == 200


def test_stalled_worker_shutdown_does_not_hold_new_sessions(tmp_path):
    from unittest.mock import Mock

    async def run():
        server = MediaServer()
        worker = Mock(returncode=None, stdin=None, wait=asyncio.Event().wait)
        server.process = worker
        await asyncio.wait_for(server.stop(), 2)
        worker.kill.assert_called_once()
        assert server.process is None
        path = tmp_path / "next.mp4"
        path.write_bytes(b"next")
        try:
            assert await server.issue(path, "video/mp4", ORIGIN)
        finally:
            await server.stop()

    asyncio.run(run())


@pytest.mark.parametrize("scheme", ["http", "https"])
def test_network_playback(settings, samples, scheme):
    import socket

    from fastapi.testclient import TestClient

    from reelvault.main import create_app
    from reelvault.playback_metrics import registry

    from .conftest import HEADERS, login, upload_ready

    metric = "reelvault_rust_first_chunk_seconds_count"
    before = registry.get_sample_value(metric)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        settings.media_port = sock.getsockname()[1]
    settings.media_lan = scheme == "http"
    settings.media_proxy = scheme == "https"
    origin = f"{scheme}://library.example:8443"
    app = create_app(settings)
    with TestClient(app, base_url=origin, client=("192.168.1.5", 1234), headers=HEADERS) as client:
        login(client)
        video = upload_ready(client, samples["a"])
        endpoint = f"/api/videos/{video['id']}/local-stream?v=1"
        assert client.post(endpoint, headers={"Origin": "https://other"}).json() == {"url": None}
        headers = {"Origin": origin}
        url = client.post(endpoint, headers=headers).json()["url"]
        prefix = (
            "/_media/" if scheme == "https" else f"http://library.example:{settings.media_port}/"
        )
        assert url.startswith(prefix)
        token = url.removeprefix(prefix)
        assert len(token) == 64
        target = f"http://127.0.0.1:{settings.media_port}/{token}"
        with httpx.Client(trust_env=False) as media:
            assert media.get(target, headers={"Origin": "https://other"}).status_code == 403
            part = media.get(target, headers={**headers, "Range": "bytes=3-15"})
            assert part.status_code == 206
            assert part.content == samples["a"].read_bytes()[3:16]
    assert registry.get_sample_value(metric) == before + 1


def test_queued_grant_timeout_keeps_playback_alive(tmp_path):
    path = tmp_path / "movie.mp4"
    path.write_bytes(b"movie")

    async def run():
        server = MediaServer()
        try:
            url = await server.issue(path, "video/mp4", ORIGIN)
            assert url
            async with server.lock:
                assert await server.issue(path, "video/mp4", ORIGIN) is None
            async with httpx.AsyncClient(trust_env=False) as client:
                assert (await client.get(url, headers={"Origin": ORIGIN})).content == b"movie"
        finally:
            await server.stop()

    asyncio.run(run())
