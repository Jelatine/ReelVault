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
