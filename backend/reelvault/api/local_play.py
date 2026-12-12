import os
import shutil
import subprocess
import sys
from pathlib import Path

from fastapi import APIRouter, Depends, Request
from sqlalchemy.orm import Session

from ..auth import require_auth
from ..config import Settings
from ..db import get_db
from ..errors import APIError
from ..library import VIDEO_EXTENSIONS, abs_path
from .deps import get_settings
from .videos import get_video

router = APIRouter(prefix="/api", dependencies=[Depends(require_auth)])


def available(request: Request) -> bool:
    if not request.client or request.client.host not in {"127.0.0.1", "::1"}:
        return False
    if request.url.hostname not in {"localhost", "127.0.0.1", "::1"}:
        return False
    if "forwarded" in request.headers or "x-forwarded-for" in request.headers:
        return False
    if sys.platform == "darwin":
        return Path("/usr/bin/open").exists()
    if sys.platform == "win32":
        return True
    return bool(shutil.which("xdg-open") and (os.getenv("DISPLAY") or os.getenv("WAYLAND_DISPLAY")))


@router.get("/local-play")
def capability(request: Request) -> bool:
    return available(request)


def launch(path: Path) -> None:
    if sys.platform == "win32":
        os.startfile(path)
    else:
        command = "/usr/bin/open" if sys.platform == "darwin" else "xdg-open"
        subprocess.run([command, str(path)], check=True, timeout=10)


@router.post("/videos/{video_id}/local-play")
def play(
    video_id: str,
    request: Request,
    db: Session = Depends(get_db, scope="function"),
    settings: Settings = Depends(get_settings),
) -> dict[str, bool]:
    if not available(request):
        raise APIError(403, code="forbidden")
    video = get_video(db, video_id)
    path = abs_path(settings, video.file_path).resolve()
    if video.status != "ready" or not path.is_file() or path.suffix.lower() not in VIDEO_EXTENSIONS:
        raise APIError(409, "视频尚未就绪", code="video_not_ready")
    try:
        launch(path)
    except (OSError, subprocess.SubprocessError) as exc:
        raise APIError(503, "无法启动本地播放器", code="local_play_failed") from exc
    return {"ok": True}
