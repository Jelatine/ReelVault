"""Local-only application boundaries, including old deployment configurations."""

import asyncio

import pytest

from reelvault.config import Settings
from reelvault.jobs.handlers import HANDLERS
from reelvault.media.ffmpeg import FFmpegError, ffmpeg_args, ffprobe_json, run_command


def test_removed_services_are_not_registered(client):
    assert not hasattr(client.app.state, "updater")
    assert not Settings.model_fields.keys() & {
        "update_check",
        "vision_enabled",
        "transcription_enabled",
        "link_import_enabled",
        "s3",
    }
    assert not HANDLERS.keys() & {
        "ai_analyze",
        "vision_index",
        "transcribe",
        "original_cache",
        "link_import",
    }
    for path in (
        "/docs",
        "/redoc",
        "/api/system/update",
        "/api/visual-search/status",
        "/api/ai/status",
        "/api/system/link-import",
        "/api/videos/1/transcription",
    ):
        assert client.get(path).status_code == 404
    # With the SPA mounted, its GET fallback gives 405 for an unknown POST.
    for path in ("/api/system/update/check", "/api/system/update/apply", "/api/import-links"):
        assert client.post(path, json={}).status_code in {404, 405}


def test_legacy_remote_default_uses_primary_disk():
    assert Settings(storage_default="s3").storage_default == "local"


def test_media_tools_reject_network_protocols():
    url = "http://127.0.0.1:1/video.mp4"
    with pytest.raises(FFmpegError, match="whitelist"):
        asyncio.run(ffprobe_json("ffprobe", url))
    command = ffmpeg_args("ffmpeg", ["-i", url, "-f", "null", "-"])
    with pytest.raises(FFmpegError, match="whitelist"):
        asyncio.run(run_command(command))
