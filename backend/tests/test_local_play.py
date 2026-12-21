from pathlib import Path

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


def test_local_play_with_configured_player_and_reveal(client, samples, monkeypatch):
    monkeypatch.setattr(local_play, "available", lambda request: True)
    video = upload_ready(client, samples["a"])

    assert client.get("/api/local-play/settings").json() == {
        "player": "",
        "supports_seek": False,
    }
    updated = client.put("/api/local-play/settings", json={"player": "mpv"})
    assert updated.status_code == 200
    assert updated.json() == {"player": "mpv", "supports_seek": True}

    calls = []
    monkeypatch.setattr(
        local_play,
        "launch_with_player",
        lambda path, player, pos: (calls.append((path, player, pos)), True)[1],
    )
    res = client.post(f"/api/videos/{video['id']}/local-play", json={"position": 42.5})
    assert res.status_code == 200
    assert res.json() == {"ok": True, "seek_applied": True}
    assert len(calls) == 1
    assert calls[0][1] == "mpv"
    assert calls[0][2] == 42.5

    revealed = []
    monkeypatch.setattr(local_play, "reveal", revealed.append)
    rev = client.post(f"/api/videos/{video['id']}/reveal")
    assert rev.status_code == 200
    assert rev.json() == {"ok": True}
    assert len(revealed) == 1
    assert revealed[0].read_bytes() == samples["a"].read_bytes()


def test_build_player_command():
    sample = Path("/tmp/demo.mp4")
    assert local_play.build_player_command("", sample, 10.0) is None
    assert local_play.build_player_command("mpv", sample, 12.5) == [
        "mpv",
        "--start=12.50",
        str(sample),
    ]
    assert local_play.build_player_command("vlc", sample, 90.0)[-2:] == [
        "--start-time=90.00",
        str(sample),
    ]
    assert local_play.build_player_command("PotPlayerMini64.exe", sample, 3665.0) == [
        "PotPlayerMini64.exe",
        str(sample),
        "/seek=01:01:05",
    ]
    assert local_play.build_player_command("custom-player", sample, 10.0) == [
        "custom-player",
        str(sample),
    ]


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
