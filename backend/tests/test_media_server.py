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
                assert response.headers["Access-Control-Allow-Origin"] == ORIGIN
        finally:
            await server.stop()

    asyncio.run(run())
