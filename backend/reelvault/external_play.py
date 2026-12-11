"""Mint and resolve short-lived tokens for local-player original playback."""

from __future__ import annotations

from datetime import timedelta
from typing import Any

from sqlalchemy import delete
from sqlalchemy.orm import Session

from .auth import hash_token, new_token
from .models import ExternalPlayToken, Video, utcnow

TTL = timedelta(hours=6)


def purge_expired(db: Session) -> None:
    db.execute(delete(ExternalPlayToken).where(ExternalPlayToken.expires_at <= utcnow()))
    db.commit()


def mint(db: Session, video: Video, user_id: int) -> tuple[str, ExternalPlayToken]:
    purge_expired(db)
    token = new_token()
    now = utcnow()
    row = ExternalPlayToken(
        token_hash=hash_token(token),
        video_id=video.id,
        user_id=user_id,
        created_at=now,
        expires_at=now + TTL,
    )
    db.add(row)
    db.commit()
    return token, row


def lookup(db: Session, token: str) -> Video | None:
    if not token or len(token) > 128:
        return None
    purge_expired(db)
    row = db.get(ExternalPlayToken, hash_token(token))
    if row is None or row.expires_at <= utcnow():
        return None
    video = db.get(Video, row.video_id)
    if video is None or video.deleted_at is not None or video.status != "ready":
        return None
    return video


def minted_payload(token: str, row: ExternalPlayToken) -> dict[str, Any]:
    return {
        "url": f"/api/external-play/{token}",
        "expires_at": row.expires_at.isoformat(),
    }
