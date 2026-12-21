from __future__ import annotations

import asyncio
import contextlib
import logging
import shutil
import time
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

from fastapi import FastAPI, HTTPException
from fastapi.responses import FileResponse, JSONResponse
from sqlalchemy import func, select
from starlette.types import ASGIApp, Receive, Scope, Send

from . import __version__, webdav
from .api import (
    assets,
    auto_groups,
    bookmarks,
    collections,
    dashboard,
    duplicates,
    folders,
    history,
    hls,
    images,
    jobs,
    local_play,
    locations,
    luts,
    media_probe,
    observability,
    playback,
    playback_cache,
    scenes,
    search,
    smart_folders,
    sprites,
    system,
    tags,
    two_factor,
    videos,
)
from .api import auth as auth_api
from .auth import LoginLimiter, hash_password
from .backup import backup_before_migration, library_lock
from .config import Settings
from .db import make_engine, make_sessionmaker
from .errors import install_error_handlers
from .importer import Importer
from .jobs.handlers import HANDLERS
from .jobs.manager import JobManager
from .library import abs_path
from .maintenance import maintain
from .media.capabilities import detect_capabilities
from .media.color import DEINTERLACE, detect_tone_mapper
from .media.encoding import detect_encoders
from .media.ffmpeg import ffmpeg_version
from .media.timing import log_timing_backend
from .media_server import MediaServer
from .migrate import upgrade
from .models import HlsPackage, RuntimeSetting, Upload, User, Video
from .observability import prune_audit
from .playback_cache import HEVC_PATH
from .playback_metrics import PlaybackMetrics

log = logging.getLogger("reelvault")

SAFE_METHODS = {"GET", "HEAD", "OPTIONS"}
CSRF_HEADER = b"x-requested-with"


def ignore_client_resets(loop: asyncio.AbstractEventLoop) -> None:
    """Windows' proactor loop logs a traceback when a browser drops a connection it
    was still streaming (leaving a playing video); the connection is already gone."""
    fallback = loop.get_exception_handler()

    def handle(loop: asyncio.AbstractEventLoop, context: dict[str, Any]) -> None:
        callback = getattr(context.get("handle"), "_callback", None)
        if isinstance(context.get("exception"), ConnectionResetError) and (
            getattr(callback, "__name__", "") == "_call_connection_lost"
        ):
            return
        if fallback is None:
            loop.default_exception_handler(context)
        else:
            fallback(loop, context)

    loop.set_exception_handler(handle)


class CSRFMiddleware:
    """State-changing API calls must carry X-Requested-With, which browsers never add
    to cross-site form posts. Together with SameSite cookies this blocks CSRF."""

    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if (
            scope["type"] == "http"
            and scope["method"] not in SAFE_METHODS
            and scope["path"].startswith("/api/")
            and not any(k == CSRF_HEADER for k, _ in scope["headers"])
        ):
            response = JSONResponse(
                {
                    "detail": "缺少 X-Requested-With 请求头",
                    "code": "csrf_header_missing",
                    "params": {},
                },
                status_code=403,
            )
            await response(scope, receive, send)
            return
        await self.app(scope, receive, send)


def bootstrap_admin(app: FastAPI, settings: Settings) -> None:
    with app.state.sessionmaker() as db:
        if db.scalar(select(func.count()).select_from(User)):
            return
        if settings.admin_user and settings.admin_password:
            db.add(
                User(
                    username=settings.admin_user,
                    password_hash=hash_password(settings.admin_password),
                )
            )
            db.commit()
            log.info("created admin user %s", settings.admin_user)


def cleanup_stale_uploads(app: FastAPI, settings: Settings, max_age_days: int = 7) -> None:
    cutoff = time.time() - max_age_days * 86400
    with app.state.sessionmaker() as db:
        for up in db.scalars(select(Upload)).all():
            part = settings.tmp_dir / f"upload-{up.id}.part"
            if not part.exists() or part.stat().st_mtime < cutoff:
                part.unlink(missing_ok=True)
                db.delete(up)
        db.commit()
    for d in settings.tmp_dir.glob("job-*"):
        shutil.rmtree(d, ignore_errors=True)
    with app.state.sessionmaker() as db:
        keep = {
            settings.derived_dir / p.video_id / "hls" / p.generation
            for p in db.scalars(select(HlsPackage))
        }
    for directory in settings.derived_dir.glob("*/hls/*"):
        if directory not in keep:
            shutil.rmtree(directory, ignore_errors=True)
    with app.state.sessionmaker() as db:
        copies = set()
        for v in db.scalars(select(Video)):
            for relative in (v.playable_path, (v.meta or {}).get(HEVC_PATH)):
                if relative:
                    copies.add(abs_path(settings, relative))
    for pattern in ("*/playable-*.mp4", "*/hevc-*.mp4"):
        for f in settings.derived_dir.glob(pattern):
            if f not in copies:
                f.unlink(missing_ok=True)
    # A crash during an output transfer can leave a staging file on its target disk.
    roots = [settings.library_dir, settings.exports_dir]
    roots += [entry.path / "library" for entry in settings.storage_locations.values()]
    for root in roots:
        try:
            for staged in root.glob(".reelvault-transfer-*.part"):
                staged.unlink(missing_ok=True)
        except OSError:
            log.warning("could not clean interrupted transfers on an unavailable storage location")
    for f in settings.tmp_dir.glob("frame-*"):
        f.unlink(missing_ok=True)
    for f in settings.tmp_dir.glob("import-*"):
        if f.is_file() or f.is_symlink():
            f.unlink(missing_ok=True)


def create_app(settings: Settings | None = None) -> FastAPI:
    settings = settings or Settings()

    @asynccontextmanager
    async def lifespan(app: FastAPI) -> AsyncIterator[None]:
        ignore_client_resets(asyncio.get_running_loop())
        settings.data_dir = settings.data_dir.resolve()
        settings.ensure_dirs()
        with library_lock(settings.data_dir):
            backup_before_migration(settings)
            engine = make_engine(settings.db_path)
            upgrade(engine)
            app.state.engine = engine
            app.state.sessionmaker = make_sessionmaker(engine)
            with app.state.sessionmaker() as db:
                saved_workers = db.get(RuntimeSetting, "workers")
                if saved_workers:
                    settings.workers = Settings(**saved_workers.value).workers
                saved = db.get(RuntimeSetting, "encoding")
                if saved:
                    settings.encoder = Settings(encoder=saved.value["encoder"]).encoder
                saved_hls = db.get(RuntimeSetting, "hls")
                if saved_hls:
                    validated = Settings(**saved_hls.value)
                    for key in ("hls_enabled", "hls_min_size_mb", "hls_max_cache_gb"):
                        setattr(settings, key, getattr(validated, key))
                saved_storage = db.get(RuntimeSetting, "storage")
                if saved_storage:
                    validated = Settings(**saved_storage.value)
                    settings.storage_warning_mb = validated.storage_warning_mb
                    settings.storage_warning_percent = validated.storage_warning_percent
                saved_locations = db.get(RuntimeSetting, "storage_locations")
                if saved_locations:
                    validated = Settings(**saved_locations.value)
                    settings.storage_locations = validated.storage_locations
                    settings.storage_default = validated.storage_default
                saved_webdav = db.get(RuntimeSetting, "webdav")
                if saved_webdav:
                    validated = Settings(**saved_webdav.value)
                    settings.webdav_enabled = validated.webdav_enabled
                    settings.webdav_token_hash = validated.webdav_token_hash
                saved_local_play = db.get(RuntimeSetting, "local_play")
                if saved_local_play:
                    validated = Settings(**saved_local_play.value)
                    settings.local_player = validated.local_player
            bootstrap_admin(app, settings)
            cleanup_stale_uploads(app, settings)
            app.state.ffmpeg_version = await ffmpeg_version(settings.ffmpeg)
            manager = JobManager(settings, app.state.sessionmaker, HANDLERS)
            manager.encoding.compiled = await detect_encoders(settings.ffmpeg)
            DEINTERLACE.mode = settings.deinterlace_mode
            manager.capabilities = await detect_capabilities(settings.ffmpeg)
            if manager.capabilities:
                manager.capabilities.tone_mapper = await detect_tone_mapper(
                    settings.ffmpeg, manager.capabilities.filters, settings.vaapi_device
                )
            app.state.jobs = manager
            await manager.start()
            importer = Importer(settings, app.state.sessionmaker, manager)
            app.state.importer = importer
            importer.start()
            maintenance = asyncio.create_task(maintain(settings, app.state.sessionmaker))
            verification = asyncio.create_task(manager.encoding.verify())

            with app.state.sessionmaker() as db:
                prune_audit(db, settings)
                db.commit()
            log_timing_backend()
            log.info("ReelVault %s ready, data dir %s", __version__, settings.data_dir)
            try:
                yield
            finally:
                await app.state.media_server.stop()
                await importer.stop()
                maintenance.cancel()
                verification.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await maintenance
                with contextlib.suppress(asyncio.CancelledError):
                    await verification
                await manager.stop()
                engine.dispose()

    app = FastAPI(
        title="ReelVault", version=__version__, lifespan=lifespan, docs_url=None, redoc_url=None
    )
    install_error_handlers(app)
    app.state.settings = settings
    media_host = "0.0.0.0" if settings.media_lan else "127.0.0.1"
    app.state.media_server = MediaServer(f"{media_host}:{settings.media_port}")
    app.state.totp_limiter = LoginLimiter(5, 15 * 60)
    app.state.login_limiter = LoginLimiter(
        settings.login_max_failures, settings.login_lock_minutes * 60
    )
    app.add_middleware(CSRFMiddleware)
    app.add_middleware(PlaybackMetrics)

    for r in (
        webdav.router,
        webdav.settings_router,
        auth_api.router,
        two_factor.router,
        observability.router,
        assets.router,
        auto_groups.router,
        bookmarks.router,
        images.router,
        luts.router,
        media_probe.router,
        collections.router,
        dashboard.router,
        duplicates.router,
        history.router,
        hls.router,
        playback_cache.router,
        playback.router,
        scenes.router,
        search.router,
        smart_folders.router,
        sprites.router,
        tags.router,
        videos.router,
        local_play.router,
        folders.router,
        jobs.router,
        system.router,
        locations.router,
    ):
        app.include_router(r)

    static = settings.resolve_static_dir()
    if static is not None:
        mount_spa(app, static)
    return app


def mount_spa(app: FastAPI, root: Path) -> None:
    root = root.resolve()
    index = root / "index.html"

    @app.get("/{path:path}", include_in_schema=False)
    def spa(path: str) -> FileResponse:
        if path.startswith("api/") or path.rstrip("/") in {"docs", "redoc"}:
            raise HTTPException(404)
        candidate = (root / path).resolve()
        if path and candidate.is_file() and candidate.is_relative_to(root):
            cache = "public, max-age=31536000, immutable" if path.startswith("assets/") else None
            if path in {"sw.js", "manifest.webmanifest", "offline.html"}:
                cache = "no-cache"
            return FileResponse(candidate, headers={"Cache-Control": cache} if cache else None)
        return FileResponse(index, headers={"Cache-Control": "no-cache"})
