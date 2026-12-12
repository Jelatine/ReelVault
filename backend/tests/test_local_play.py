from reelvault.api import local_play

from .conftest import upload_ready


def test_local_play(client, samples, monkeypatch):
    opened = []
    monkeypatch.setattr(local_play, "launch", opened.append)
    video = upload_ready(client, samples["a"])
    url = f"/api/videos/{video['id']}/local-play"
    assert client.get("/api/local-play").json() is False
    assert client.post(url).status_code == 403
    assert not opened
    monkeypatch.setattr(local_play, "available", lambda request: True)
    assert client.post(url).status_code == 200
    assert len(opened) == 1
    assert opened[0].read_bytes() == samples["a"].read_bytes()


def test_local_detection(monkeypatch):
    from starlette.requests import Request

    monkeypatch.setattr(local_play.sys, "platform", "win32")

    def check(peer, host, headers=()):
        return local_play.available(
            Request(
                {
                    "type": "http",
                    "client": (peer, 1234),
                    "path": "/",
                    "headers": [(b"host", host), *headers],
                }
            )
        )

    assert check("127.0.0.1", b"localhost:5173")
    assert check("::1", b"[::1]:34123")
    assert not check("192.168.1.2", b"localhost")
    assert not check("127.0.0.1", b"example.com")
    assert not check("127.0.0.1", b"localhost", [(b"x-forwarded-for", b"192.168.1.2")])
