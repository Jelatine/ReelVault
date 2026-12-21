"""Manual, on-demand cleanup for retired feature records and orphaned cache files."""

from __future__ import annotations

import shutil
from dataclasses import dataclass
from pathlib import Path
from typing import Any, cast

from sqlalchemy import delete, func, select
from sqlalchemy.engine import CursorResult
from sqlalchemy.orm import Session

from .config import Settings
from .library import abs_path
from .models import AuditEvent, HlsPackage, Job, MediaAsset, SubtitleCue, SubtitleTrack, Video
from .observability import EVENTS
from .playback_cache import HEVC_PATH


@dataclass
class _CleanupPlan:
    legacy_audit_events: int
    legacy_subtitle_tracks: int
    legacy_subtitle_cues: int
    legacy_subtitle_assets: list[MediaAsset]
    orphan_dirs: list[Path]
    orphan_files: list[Path]
    orphan_bytes: int
    skipped_active_jobs: bool


def _path_size(path: Path) -> int:
    try:
        if path.is_symlink() or path.is_file():
            return path.stat(follow_symlinks=False).st_size
        if path.is_dir():
            total = 0
            for item in path.rglob("*"):
                try:
                    if item.is_file() and not item.is_symlink():
                        total += item.stat().st_size
                except OSError:
                    continue
            return total
    except OSError:
        return 0
    return 0


def _collect(db: Session, settings: Settings) -> _CleanupPlan:
    legacy_audit = int(
        db.scalar(
            select(func.count()).select_from(AuditEvent).where(AuditEvent.event.not_in(EVENTS))
        )
        or 0
    )
    legacy_sub_tracks = int(db.scalar(select(func.count()).select_from(SubtitleTrack)) or 0)
    legacy_sub_cues = int(db.scalar(select(func.count()).select_from(SubtitleCue)) or 0)
    legacy_sub_assets = list(db.scalars(select(MediaAsset).where(MediaAsset.kind == "subtitle")))

    active_jobs = list(
        db.scalars(select(Job).where(Job.status.in_(["queued", "running", "paused"])))
    )
    active_video_ids = {vid for job in active_jobs for vid in (job.video_ids or [])}
    has_active_jobs = bool(active_jobs)

    videos = list(db.scalars(select(Video)))
    video_ids = {v.id for v in videos}
    referenced_copies: set[Path] = set()
    for v in videos:
        for relative in (v.playable_path, (v.meta or {}).get(HEVC_PATH)):
            if relative:
                referenced_copies.add(abs_path(settings, relative))

    keep_hls = {
        settings.derived_dir / p.video_id / "hls" / p.generation
        for p in db.scalars(select(HlsPackage))
    }

    orphan_dirs: list[Path] = []
    orphan_files: list[Path] = []
    seen_paths: set[Path] = set()

    if settings.derived_dir.is_dir():
        for entry in settings.derived_dir.iterdir():
            if not entry.is_dir():
                continue
            vid = entry.name
            if vid in active_video_ids:
                continue
            if vid not in video_ids:
                orphan_dirs.append(entry)
                seen_paths.add(entry)
                continue
            hls_root = entry / "hls"
            if hls_root.is_dir():
                for gen in hls_root.iterdir():
                    if gen.is_dir() and gen not in keep_hls and gen not in seen_paths:
                        orphan_dirs.append(gen)
                        seen_paths.add(gen)
            for pattern in ("playable-*.mp4", "hevc-*.mp4"):
                for copy in entry.glob(pattern):
                    if copy not in referenced_copies and copy not in seen_paths:
                        orphan_files.append(copy)
                        seen_paths.add(copy)

    if settings.tmp_dir.is_dir() and not has_active_jobs:
        for pattern in ("job-*", "frame-*", "import-*"):
            for entry in settings.tmp_dir.glob(pattern):
                if entry in seen_paths:
                    continue
                if entry.is_dir() and not entry.is_symlink():
                    orphan_dirs.append(entry)
                else:
                    orphan_files.append(entry)
                seen_paths.add(entry)

    orphan_bytes = sum(_path_size(p) for p in orphan_dirs) + sum(
        _path_size(p) for p in orphan_files
    )
    for asset in legacy_sub_assets:
        orphan_bytes += _path_size(abs_path(settings, asset.file_path))

    return _CleanupPlan(
        legacy_audit_events=legacy_audit,
        legacy_subtitle_tracks=legacy_sub_tracks,
        legacy_subtitle_cues=legacy_sub_cues,
        legacy_subtitle_assets=legacy_sub_assets,
        orphan_dirs=orphan_dirs,
        orphan_files=orphan_files,
        orphan_bytes=orphan_bytes,
        skipped_active_jobs=has_active_jobs,
    )


def inspect_cleanup(db: Session, settings: Settings) -> dict[str, Any]:
    plan = _collect(db, settings)
    return {
        "legacy_audit_events": plan.legacy_audit_events,
        "legacy_subtitle_tracks": plan.legacy_subtitle_tracks,
        "legacy_subtitle_cues": plan.legacy_subtitle_cues,
        "legacy_subtitle_assets": len(plan.legacy_subtitle_assets),
        "orphan_items": len(plan.orphan_dirs) + len(plan.orphan_files),
        "reclaimable_bytes": plan.orphan_bytes,
        "skipped_active_jobs": plan.skipped_active_jobs,
    }


def run_cleanup(db: Session, settings: Settings) -> dict[str, Any]:
    plan = _collect(db, settings)

    audit_deleted = 0
    if plan.legacy_audit_events:
        result = cast(
            CursorResult[Any],
            db.execute(delete(AuditEvent).where(AuditEvent.event.not_in(EVENTS))),
        )
        audit_deleted = int(result.rowcount or 0)

    cues_deleted = 0
    tracks_deleted = 0
    assets_deleted = 0
    asset_files_to_remove: list[Path] = []
    if plan.legacy_subtitle_cues:
        cues_deleted = int(cast(CursorResult[Any], db.execute(delete(SubtitleCue))).rowcount or 0)
    if plan.legacy_subtitle_tracks:
        tracks_deleted = int(
            cast(CursorResult[Any], db.execute(delete(SubtitleTrack))).rowcount or 0
        )
    if plan.legacy_subtitle_assets:
        for asset in plan.legacy_subtitle_assets:
            asset_files_to_remove.append(abs_path(settings, asset.file_path))
            db.delete(asset)
        assets_deleted = len(plan.legacy_subtitle_assets)

    db.commit()

    removed_items = 0
    freed_bytes = 0
    for path in asset_files_to_remove:
        size = _path_size(path)
        try:
            path.unlink(missing_ok=True)
            freed_bytes += size
        except OSError:
            continue
    for directory in plan.orphan_dirs:
        size = _path_size(directory)
        try:
            shutil.rmtree(directory)
            removed_items += 1
            freed_bytes += size
        except OSError:
            continue
    for file_path in plan.orphan_files:
        size = _path_size(file_path)
        try:
            file_path.unlink(missing_ok=True)
            removed_items += 1
            freed_bytes += size
        except OSError:
            continue

    return {
        "legacy_audit_events": audit_deleted,
        "legacy_subtitle_tracks": tracks_deleted,
        "legacy_subtitle_cues": cues_deleted,
        "legacy_subtitle_assets": assets_deleted,
        "orphan_items": removed_items,
        "reclaimed_bytes": freed_bytes,
        "skipped_active_jobs": plan.skipped_active_jobs,
    }
