"""Authenticated minting and cookie-free playback for local players."""

from __future__ import annotations

import mimetypes
from typing import Any

from fastapi import APIRouter, Depends, Request, status
from fastapi.responses import Response
from sqlalchemy.orm import Session

from ..auth import CurrentAuth, require_auth
from ..config import Settings
from ..db import get_db
from ..errors import APIError
from ..external_play import lookup, mint, minted_payload
from ..library import abs_path
from ..original_response import original_response
from .deps import get_settings
from .videos import get_video

auth_router = APIRouter(prefix="/api", tags=["external-play"], dependencies=[Depends(require_auth)])
public_router = APIRouter(prefix="/api", tags=["external-play"])


@auth_router.post("/videos/{video_id}/external-play")
def create_external_play(
    video_id: str,
    auth: CurrentAuth = Depends(require_auth),
    db: Session = Depends(get_db, scope="function"),
) -> dict[str, Any]:
    video = get_video(db, video_id)
    if video.status != "ready":
        raise APIError(status.HTTP_409_CONFLICT, "视频尚未就绪", code="video_not_ready")
    token, row = mint(db, video, auth.user_id)
    return minted_payload(token, row)


@public_router.api_route("/external-play/{token}", methods=["GET", "HEAD"])
def play_external(
    token: str,
    request: Request,
    db: Session = Depends(get_db, scope="function"),
    settings: Settings = Depends(get_settings),
) -> Response:
    video = lookup(db, token)
    if video is None:
        raise APIError(
            status.HTTP_404_NOT_FOUND, "播放链接无效或已过期", code="external_play_invalid"
        )
    path = abs_path(settings, video.file_path)
    media_type = mimetypes.guess_type(path.name)[0] or "video/mp4"
    if path.suffix == ".mkv":
        media_type = "video/x-matroska"
    return original_response(
        request,
        settings,
        video.file_path,
        path,
        media_type=media_type,
        filename=f"{video.title}{path.suffix}",
        headers={"Cache-Control": "private, no-store"},
    )
