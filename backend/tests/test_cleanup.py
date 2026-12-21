from __future__ import annotations

import warnings

from sqlalchemy import select

from reelvault.models import AuditEvent, Job, MediaAsset, SubtitleCue, SubtitleTrack

from .conftest import upload_ready


def test_manual_cleanup_preview_and_execute(client, settings, samples):
    video = upload_ready(client, samples["a"])

    sub_file = settings.assets_dir / "legacy-sub.srt"
    sub_file.write_text("1\n00:00:00,000 --> 00:00:01,000\nhello\n", encoding="utf-8")
    orphan_dir = settings.derived_dir / ("a" * 32)
    orphan_dir.mkdir(parents=True)
    (orphan_dir / "poster.jpg").write_bytes(b"x" * 128)
    stale_tmp = settings.tmp_dir / "frame-stale.jpg"
    stale_tmp.write_bytes(b"y" * 64)

    with client.app.state.sessionmaker() as db:
        db.add(AuditEvent(event="upgrade_started", actor="admin", peer="", details={}))
        asset = MediaAsset(
            kind="subtitle",
            name="legacy.srt",
            file_path="assets/legacy-sub.srt",
            sha256="0" * 64,
            size=sub_file.stat().st_size,
        )
        db.add(asset)
        db.flush()
        track = SubtitleTrack(
            video_id=video["id"],
            asset_id=asset.id,
            label="Legacy",
            language="zh",
        )
        db.add(track)
        db.flush()
        db.add(SubtitleCue(track_id=track.id, start=0.0, end=1.0, text="hello"))
        db.commit()

    preview = client.get("/api/system/cleanup")
    assert preview.status_code == 200
    data = preview.json()
    assert data["legacy_audit_events"] == 1
    assert data["legacy_subtitle_tracks"] == 1
    assert data["legacy_subtitle_cues"] == 1
    assert data["legacy_subtitle_assets"] == 1
    assert data["orphan_items"] >= 2
    assert data["reclaimable_bytes"] >= 192
    assert data["skipped_active_jobs"] is False

    res = client.post("/api/system/cleanup")
    assert res.status_code == 200
    done = res.json()
    assert done["legacy_audit_events"] == 1
    assert done["legacy_subtitle_tracks"] == 1
    assert done["legacy_subtitle_cues"] == 1
    assert done["legacy_subtitle_assets"] == 1
    assert done["orphan_items"] >= 2
    assert not orphan_dir.exists()
    assert not stale_tmp.exists()
    assert not sub_file.exists()

    after = client.get("/api/system/cleanup").json()
    assert after["legacy_audit_events"] == 0
    assert after["legacy_subtitle_tracks"] == 0
    assert after["orphan_items"] == 0


def test_cleanup_skips_tmp_and_active_video_dirs_when_jobs_active(client, settings, samples):
    upload_ready(client, samples["a"])
    active_vid = "b" * 32
    active_dir = settings.derived_dir / active_vid
    active_dir.mkdir(parents=True)
    (active_dir / "temp.bin").write_bytes(b"z" * 32)
    tmp_job = settings.tmp_dir / "job-active"
    tmp_job.mkdir(parents=True)
    (tmp_job / "work.mp4").write_bytes(b"w" * 32)

    with client.app.state.sessionmaker() as db:
        db.add(Job(kind="edit", status="paused", video_ids=[active_vid], params={}))
        db.commit()

    preview = client.get("/api/system/cleanup").json()
    assert preview["skipped_active_jobs"] is True
    assert preview["orphan_items"] == 0

    client.post("/api/system/cleanup")
    assert active_dir.exists()
    assert tmp_job.exists()
    with client.app.state.sessionmaker() as db:
        assert db.scalar(select(Job)) is not None


def test_openapi_has_no_duplicate_operation_ids(client):
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        client.app.openapi_schema = None
        client.app.openapi()
    duplicates = [w for w in caught if "Duplicate Operation ID" in str(w.message)]
    assert duplicates == []
