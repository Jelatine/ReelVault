from __future__ import annotations

import os

import pytest
from sqlalchemy import select

from reelvault.content_search import parse_vtt
from reelvault.models import SubtitleCue, SubtitleTrack

from .conftest import upload_ready

VTT = """WEBVTT

00:00:00.250 --> 00:00:01.500
<b>Purple elephant</b> &amp; 100%_literal

00:00:02.000 --> 00:00:03.000
今天去海边散步
"""


def attach(client, video, content=VTT):
    response = client.post("/api/subtitle-assets", files={"file": ("speech.vtt", content.encode())})
    assert response.status_code == 200, response.text
    asset = response.json()
    response = client.post(
        f"/api/videos/{video['id']}/subtitles",
        json={"asset_id": asset["id"], "label": "Speech", "language": "en"},
    )
    assert response.status_code == 200, response.text
    return response.json()["id"]


def search(client, q, **params):
    response = client.get("/api/content-search", params={"q": q, **params})
    assert response.status_code == 200, response.text
    return response.json()


def test_timed_subtitle_fts_short_chinese_literals_and_filters(client, samples):
    video = upload_ready(client, samples["a"])
    track = attach(client, video)
    hit = search(client, "purple elephant")
    assert hit["total"] == 1
    item = hit["items"][0]
    assert item["start"] == 0.25 and item["end"] == 1.5
    assert item["text"] == "Purple elephant & 100%_literal"
    assert item["url"] == f"/videos/{video['id']}?t=0.250"
    assert item["track_id"] == track
    assert search(client, "海边")["items"][0]["start"] == 2
    assert search(client, "今天去海边")["total"] == 1
    assert search(client, "100%_literal")["total"] == 1
    assert search(client, "%_")["total"] == 1
    assert search(client, '" OR purple')["total"] == 0
    assert search(client, "purple 海边")["total"] == 0
    assert search(client, "purple rating:>=4")["total"] == 0
    client.patch(f"/api/videos/{video['id']}", json={"rating": 5, "tags": ["旅行"]})
    assert search(client, "purple rating:>=4 tag:旅行")["total"] == 1
    assert search(client, "purple", page=2, page_size=1)["items"] == []
    assert search(client, "")["total"] == 0
    assert client.get("/api/content-search?q=purple").headers["cache-control"] == "no-store"
    assert client.get("/api/content-search", params={"q": "x" * 513}).status_code == 422
    client.cookies.clear()
    assert client.get("/api/content-search?q=purple").status_code == 401


def test_index_detach_trash_restore_source_changes_and_cascade(client, samples, settings):
    from reelvault.library import abs_path

    video = upload_ready(client, samples["a"])
    track = attach(client, video)
    client.delete(f"/api/videos/{video['id']}")
    assert search(client, "purple")["total"] == 0
    client.post(f"/api/videos/{video['id']}/restore")
    assert search(client, "purple")["total"] == 1
    path = abs_path(settings, video["file_path"]) if "file_path" in video else None
    if path is None:
        from reelvault.models import Video

        with client.app.state.sessionmaker() as db:
            path = abs_path(settings, db.get(Video, video["id"]).file_path)
    stamp = path.stat()
    os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns + 1000000))
    assert search(client, "purple")["total"] == 0
    os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    assert search(client, "purple")["total"] == 1
    client.delete(f"/api/videos/{video['id']}/subtitles/{track}")
    assert search(client, "purple")["total"] == 0
    attach(client, video)
    client.delete(f"/api/videos/{video['id']}")
    client.delete(f"/api/videos/{video['id']}?permanent=true")
    with client.app.state.sessionmaker() as db:
        assert not list(db.scalars(select(SubtitleCue)))
        assert not list(db.scalars(select(SubtitleTrack)))


def test_vtt_parser_strips_markup_and_rejects_invalid_time():
    assert parse_vtt(VTT.encode())[0]["text"] == "Purple elephant & 100%_literal"
    with pytest.raises(ValueError):
        parse_vtt(b"WEBVTT\n\n00:99.000 --> 00:99.500\nbad\n")


def test_restart_backfills_legacy_subtitles_and_migration_round_trip(settings, samples):
    from alembic import command
    from fastapi.testclient import TestClient

    from reelvault.db import make_engine
    from reelvault.main import create_app
    from reelvault.migrate import alembic_config, upgrade

    from .conftest import HEADERS, login

    with TestClient(create_app(settings), headers=HEADERS) as client:
        login(client)
        video = upload_ready(client, samples["a"])
        attach(client, video)
    engine = make_engine(settings.db_path)
    cfg = alembic_config(str(engine.url))
    with engine.begin() as conn:
        cfg.attributes["connection"] = conn
        command.downgrade(cfg, "0028")
        assert "generated" not in [
            row[1] for row in conn.exec_driver_sql("PRAGMA table_info(subtitle_tracks)")
        ]
    upgrade(engine)
    engine.dispose()
    with TestClient(create_app(settings), headers=HEADERS) as client:
        login(client)
        assert search(client, "purple")["total"] == 1
        assert search(client, "海边")["total"] == 1
