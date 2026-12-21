from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

from fastapi import APIRouter, Body, Depends, Request
from pydantic import BaseModel, Field, field_validator
from sqlalchemy.orm import Session

from ..auth import require_auth
from ..config import Settings
from ..db import get_db
from ..errors import APIError
from ..library import VIDEO_EXTENSIONS, abs_path
from ..models import RuntimeSetting
from .deps import get_settings
from .videos import get_video

router = APIRouter(prefix="/api", dependencies=[Depends(require_auth)])


class LocalPlayBody(BaseModel):
    position: float | None = Field(default=None, ge=0)


class LocalPlayerPreference(BaseModel):
    player: str = Field(default="", max_length=512)

    @field_validator("player")
    @classmethod
    def clean_player(cls, value: str) -> str:
        cleaned = value.strip()
        if any(ord(ch) < 32 for ch in cleaned):
            raise ValueError("Invalid player path")
        return cleaned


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


def _player_kind(player: str) -> str:
    name = Path(player.strip()).name.lower()
    if name.endswith(".exe"):
        name = name[:-4]
    if name.endswith(".app"):
        name = name[:-4]
    if "iina" in name:
        return "iina"
    if "mpv" in name:
        return "mpv"
    if "vlc" in name:
        return "vlc"
    if "potplayer" in name:
        return "potplayer"
    return "custom" if name else "default"


def player_supports_seek(player: str) -> bool:
    return _player_kind(player) in {"mpv", "iina", "vlc", "potplayer"}


def _format_hms(seconds: float) -> str:
    total = max(0, int(seconds))
    hours, rem = divmod(total, 3600)
    minutes, secs = divmod(rem, 60)
    return f"{hours:02d}:{minutes:02d}:{secs:02d}"


def build_player_command(
    player: str, path: Path, position: float | None = None
) -> list[str] | None:
    exe = player.strip()
    if not exe:
        return None
    kind = _player_kind(exe)
    pos = position if position is not None and position > 0 else None

    if kind == "iina":
        iina_cli = shutil.which("iina-cli")
        app_cli = Path("/Applications/IINA.app/Contents/MacOS/iina-cli")
        resolved = iina_cli or (str(app_cli) if app_cli.is_file() else None)
        if exe.lower() in {"iina", "iina-cli", "/applications/iina.app"} and resolved:
            exe = resolved
        elif exe.lower() in {"iina", "/applications/iina.app"} and sys.platform == "darwin":
            return ["/usr/bin/open", "-a", "IINA", str(path)]
        args = [exe]
        if pos is not None:
            args.append(f"--mpv-start={pos:.2f}")
        args.append(str(path))
        return args

    if kind == "mpv":
        args = [exe]
        if pos is not None:
            args.append(f"--start={pos:.2f}")
        args.append(str(path))
        return args

    if kind == "vlc":
        app_bin = Path("/Applications/VLC.app/Contents/MacOS/VLC")
        if (
            exe.lower() in {"vlc", "/applications/vlc.app"}
            and sys.platform == "darwin"
            and app_bin.is_file()
        ):
            exe = str(app_bin)
        args = [exe]
        if pos is not None:
            args.append(f"--start-time={pos:.2f}")
        args.append(str(path))
        return args

    if kind == "potplayer":
        args = [exe, str(path)]
        if pos is not None:
            args.append(f"/seek={_format_hms(pos)}")
        return args

    return [exe, str(path)]


@router.get("/local-play")
def capability(request: Request) -> bool:
    return available(request)


@router.get("/local-play/settings")
def local_play_settings(
    request: Request,
    settings: Settings = Depends(get_settings),
) -> dict[str, Any]:
    if not available(request):
        raise APIError(403, code="forbidden")
    return {
        "player": settings.local_player,
        "supports_seek": player_supports_seek(settings.local_player),
    }


@router.put("/local-play/settings")
def update_local_play_settings(
    body: LocalPlayerPreference,
    request: Request,
    db: Session = Depends(get_db, scope="function"),
    settings: Settings = Depends(get_settings),
) -> dict[str, Any]:
    if not available(request):
        raise APIError(403, code="forbidden")
    saved = db.get(RuntimeSetting, "local_play")
    payload = {"local_player": body.player}
    if saved is None:
        db.add(RuntimeSetting(key="local_play", value=payload))
    else:
        saved.value = payload
    db.commit()
    settings.local_player = body.player
    return {
        "player": settings.local_player,
        "supports_seek": player_supports_seek(settings.local_player),
    }


def launch(path: Path) -> None:
    if sys.platform == "win32":
        os.startfile(path)
    else:
        command = "/usr/bin/open" if sys.platform == "darwin" else "xdg-open"
        subprocess.run([command, str(path)], check=True, timeout=10)


def launch_with_player(path: Path, player: str, position: float | None = None) -> bool:
    cmd = build_player_command(player, path, position)
    if cmd is None:
        launch(path)
        return False
    if cmd[0] == "/usr/bin/open":
        subprocess.run(cmd, check=True, timeout=10)
        return False
    subprocess.Popen(cmd, start_new_session=sys.platform != "win32")
    return bool(position is not None and position > 0 and player_supports_seek(player))


def reveal(path: Path) -> None:
    if sys.platform == "darwin":
        subprocess.run(["/usr/bin/open", "-R", str(path)], check=True, timeout=10)
    elif sys.platform == "win32":
        subprocess.Popen(["explorer.exe", f"/select,{path}"])
    else:
        subprocess.run(["xdg-open", str(path.parent)], check=True, timeout=10)


def _ready_video_path(db: Session, settings: Settings, video_id: str) -> Path:
    video = get_video(db, video_id)
    path = abs_path(settings, video.file_path).resolve()
    if video.status != "ready" or not path.is_file() or path.suffix.lower() not in VIDEO_EXTENSIONS:
        raise APIError(409, "视频尚未就绪", code="video_not_ready")
    return path


@router.post("/videos/{video_id}/local-play")
def play(
    video_id: str,
    request: Request,
    body: LocalPlayBody | None = Body(default=None),
    db: Session = Depends(get_db, scope="function"),
    settings: Settings = Depends(get_settings),
) -> dict[str, bool]:
    if not available(request):
        raise APIError(403, code="forbidden")
    path = _ready_video_path(db, settings, video_id)
    position = body.position if body else None
    try:
        if settings.local_player.strip():
            seek_applied = launch_with_player(path, settings.local_player, position)
        else:
            launch(path)
            seek_applied = False
    except (OSError, subprocess.SubprocessError) as exc:
        raise APIError(503, "无法启动本地播放器", code="local_play_failed") from exc
    return {"ok": True, "seek_applied": seek_applied}


@router.post("/videos/{video_id}/reveal")
def reveal_file(
    video_id: str,
    request: Request,
    db: Session = Depends(get_db, scope="function"),
    settings: Settings = Depends(get_settings),
) -> dict[str, bool]:
    if not available(request):
        raise APIError(403, code="forbidden")
    path = _ready_video_path(db, settings, video_id)
    try:
        reveal(path)
    except (OSError, subprocess.SubprocessError) as exc:
        raise APIError(503, "无法打开文件所在目录", code="local_reveal_failed") from exc
    return {"ok": True}
