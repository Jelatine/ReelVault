from __future__ import annotations

import asyncio
import hashlib
import re
import shutil
from pathlib import Path
from typing import Any

from pydantic import TypeAdapter

from ..library import (
    abs_path,
    apply_media_info,
    derived_dir,
    rel_path,
    stem_of,
)
from ..locations import library_root, location_of
from ..media import chapters, derive, ops
from ..media.adjust import plan_adjust
from ..media.animation import plan_animation
from ..media.assets import audio_asset, image_asset, lut_asset, subtitle_asset
from ..media.color import needs_tone_mapping, reencodes_video, sdr_commands
from ..media.composite import plan_composite
from ..media.detect import (
    MAX_SEGMENTS,
    check_integrity,
    detect_crop,
    detect_silence,
    keep_segments,
)
from ..media.effects import plan_effect
from ..media.ffmpeg import FFmpegError, FFmpegOperationalError
from ..media.loudness import measure_loudness, measure_noise_floor
from ..media.probe import MediaInfo, probe
from ..media.quality import measure_quality
from ..media.quality import metric as quality_metric
from ..media.scenes import SceneParams, detect_scenes, source_signature
from ..media.subtitles import plan_subtitle
from ..media.timing import merge_spans, snap_cut, timing_index
from ..media.transfer import move_output
from ..media.validation import validate_output
from ..media.watermark import plan_watermark
from ..models import Job, SceneAnalysis, Video, new_id, utcnow
from ..playback_cache import HEVC_PATH, HEVC_SIGNATURE, remove_copy
from ..storage import MIB, check_budget
from .ai import analyse_ai
from .duplicates import duplicates
from .links import link_import
from .manager import Handler, JobContext
from .transcription import transcribe
from .vision import index_vision

edit_params: TypeAdapter[ops.EditParams] = TypeAdapter(ops.EditParams)


async def _waveform(ctx: JobContext, video_id: str, source: Path, info: MediaInfo) -> None:
    """Audio peaks for the trim timeline; a failure only loses the waveform."""
    target = derived_dir(ctx.settings, video_id) / derive.WAVEFORM
    try:
        made = await derive.make_waveform(ctx.settings.ffmpeg, source, info, target, ctx.handle)
    except FFmpegOperationalError:
        raise
    except (FFmpegError, OSError) as error:
        ctx.log(f"音频波形生成失败：{str(error)[-300:]}", "warning")
        made = False
    with ctx.db() as db:
        current = db.get(Video, video_id)
        if current is None:
            return
        meta = dict(current.meta or {})
        if made:
            meta["waveform_version"] = int(meta.get("waveform_version", 0)) + 1
        else:
            meta.pop("waveform_version", None)
            target.unlink(missing_ok=True)
        current.meta = meta
        db.commit()


async def ingest(ctx: JobContext, job: Job) -> None:
    """Probe a library video and generate poster, preview, sprite and playable copy."""
    s = ctx.settings
    encoder = s.encoder
    video_id = job.video_ids[0]
    with ctx.db() as db:
        video = db.get(Video, video_id)
        if video is None:
            raise RuntimeError("视频不存在")
        src = abs_path(s, video.file_path)
        cover_time = video.cover_time
        custom_cover = bool((video.meta or {}).get("custom_cover"))
        version = video.asset_version
        old_playable = abs_path(s, video.playable_path) if video.playable_path else None

    try:
        from ..object_library import archive_original

        src = await archive_original(ctx, video.file_path)
        ctx.set_progress(0.12 if location_of(video.file_path) == "s3" else 0, "分析视频")
        info = await probe(s.ffprobe, str(src), ctx.handle)
        with ctx.db() as db:
            db.connection().exec_driver_sql("BEGIN IMMEDIATE")
            video = db.get(Video, video_id)
            assert video is not None
            apply_media_info(video, info, src.stat().st_size)
            required = 32 * MIB
            # HEVC-capable browsers need at most a remux, so the H.264 copy is made
            # only when a client asks for it.
            eager = (
                not info.browser_playable
                and not info.hevc_remuxable
                and src.stat().st_size <= s.playable_eager_max_mb * MIB
            )
            if eager:
                rate = (
                    max(info.bitrate, info.width * info.height * (info.fps or 30) * 0.5) + 256_000
                )
                required += int(max(0, info.duration) * rate / 8 * 1.5)
            check_budget(db, s, required, exclude_job=job.id)
            job.params = {
                **job.params,
                "storage_bytes": required,
                "storage_plan": {"local": required},
            }
            stored = db.get(Job, job.id)
            if stored:
                stored.params = {
                    **stored.params,
                    "storage_bytes": required,
                    "storage_plan": {"local": required},
                }
            db.commit()

        out = derived_dir(s, video_id)
        steps = 5 if eager else 4

        ctx.stage(1, steps, "生成封面")
        if not custom_cover:
            if cover_time is None:
                t = await derive.choose_cover_time(s.ffmpeg, src, info, ctx.handle)
                with ctx.db() as db:
                    current = db.get(Video, video_id)
                    if current is not None:
                        current.meta = {**(current.meta or {}), "auto_cover_time": t}
                        db.commit()
            else:
                t = cover_time
            await derive.extract_frame(
                s.ffmpeg, src, info, out / derive.POSTER, t, handle=ctx.handle
            )
        _update(ctx, video_id, has_poster=True)

        ctx.check_canceled()
        await ctx.before_derived_stage()
        ctx.stage(2, steps, "生成预览片段")
        preview_encoding = await derive.make_preview(
            s.ffmpeg,
            src,
            info,
            out / derive.PREVIEW,
            ctx.handle,
            encoding=ctx.manager.encoding,
            encoder=encoder,
        )
        _set_job(ctx, job.id, params={**job.params, "preview_encoding": preview_encoding})
        _update(ctx, video_id, has_preview=True)

        await ctx.before_derived_stage()
        cb = ctx.stage(3, steps, "生成进度条缩略图")
        await derive.make_sprite(s.ffmpeg, src, info, out, ctx.handle, cb, ffprobe=s.ffprobe)
        vtt = out / derive.VTT
        # Absolute URL: players resolve cue images against the page, not the VTT file.
        sprite_url = f"/api/videos/{video_id}/{derive.SPRITE}?v={version}"
        vtt.write_text(vtt.read_text().replace(derive.SPRITE, sprite_url), newline="\n")
        _update(ctx, video_id, has_sprite=True)
        await ctx.before_derived_stage()
        await _waveform(ctx, video_id, src, info)

        playable: str | None = None
        if eager:
            await ctx.before_derived_stage()
            cb = ctx.stage(4, steps, "转码为浏览器可播放格式")
            target = out / derive.PLAYABLE
            playable_encoding = await derive.make_playable(
                s.ffmpeg,
                src,
                info,
                target,
                ctx.handle,
                cb,
                encoding=ctx.manager.encoding,
                encoder=encoder,
            )
            with ctx.db() as db:
                stored = db.get(Job, job.id)
                if stored:
                    stored.params = {**stored.params, "playable_encoding": playable_encoding}
                    db.commit()
            playable = rel_path(s, target)
        ctx.check_canceled()
        with ctx.db() as db:
            db.connection().exec_driver_sql("BEGIN IMMEDIATE")
            current = db.get(Video, video_id)
            assert current is not None
            current.playable_path, current.status, current.error = playable, "ready", None
            current.meta = {
                k: v for k, v in (current.meta or {}).items() if k != "playable_signature"
            }
            if playable:
                current.meta = {**current.meta, "playable_signature": source_signature(src)}
            # Only retire the exact inputs after the merged result is ready.
            stored = db.get(Job, job.id)
            if stored and current.deleted_at is None:
                for source in stored.params.get("merge_sources_to_trash", []):
                    original = db.get(Video, source["id"])
                    if (
                        original is not None
                        and original.id != video_id
                        and original.deleted_at is None
                        and original.file_path == source["file_path"]
                        and original.size == source["size"]
                    ):
                        original.deleted_at = utcnow()
                stored.params = {
                    k: v for k, v in stored.params.items() if k != "merge_sources_to_trash"
                }
            db.commit()
        if old_playable and old_playable != (out / derive.PLAYABLE if playable else None):
            remove_copy(s, video_id, old_playable)
        if s.integrity_check:
            # Low priority: a full decode should not delay edits or other imports.
            try:
                with ctx.db() as db:
                    ctx.manager.submit(db, "integrity", {}, [video_id], priority=0)
            except Exception as error:
                ctx.log(f"未能安排完整解码检查：{error}", "warning")
    except Exception as e:
        _update(ctx, video_id, status="error", error=str(e)[:2000])
        raise


def _update(ctx: JobContext, video_id: str, **fields: object) -> None:
    with ctx.db() as db:
        video = db.get(Video, video_id)
        if video is None:
            return
        for k, v in fields.items():
            setattr(video, k, v)
        db.commit()


async def _load_sources(
    ctx: JobContext, ids: list[str], *, allow_deleted: bool = False
) -> list[tuple[Path, MediaInfo, Video]]:
    out = []
    for vid in ids:
        with ctx.db() as db:
            video = db.get(Video, vid)
            if video is None or (video.deleted_at is not None and not allow_deleted):
                raise RuntimeError("源视频不存在或已删除")
            db.expunge(video)
        path = abs_path(ctx.settings, video.file_path)
        out.append((path, await probe(ctx.settings.ffprobe, str(path), ctx.handle), video))
    return out


async def edit(ctx: JobContext, job: Job) -> None:
    s = ctx.settings
    params = edit_params.validate_python(job.params["edit"])
    asset = None
    if isinstance(params, ops.AdjustParams):
        with ctx.db() as db:
            asset = lut_asset(db, s, params)
        if asset and job.params.get("lut_sha256", asset.sha256) != asset.sha256:
            raise RuntimeError("LUT 素材版本已变化")
    if isinstance(params, ops.WatermarkParams):
        with ctx.db() as db:
            asset = image_asset(db, s, params)
        if asset and job.params.get("image_sha256", asset.sha256) != asset.sha256:
            raise RuntimeError("图片素材版本已变化")
    if isinstance(params, ops.SubtitleParams):
        with ctx.db() as db:
            asset = subtitle_asset(db, s, params)
        if asset and job.params.get("subtitle_sha256", asset.sha256) != asset.sha256:
            raise RuntimeError("字幕素材版本已变化")
    if isinstance(params, ops.AudioParams):
        with ctx.db() as db:
            asset = audio_asset(db, s, params)
        if asset and job.params.get("audio_sha256", asset.sha256) != asset.sha256:
            raise RuntimeError("音频素材版本已变化")
    output = job.params.get("output") or {}
    replace = output.get("mode") == "replace"

    ids = (
        params.video_ids
        if isinstance(params, (ops.MergeParams, ops.CompositeParams))
        else job.video_ids[:1]
    )
    ctx.set_progress(0, "读取源视频")
    loaded = await _load_sources(ctx, ids, allow_deleted=bool(job.params.get("history_replay")))
    expected = job.params.get("source_versions")
    if expected and any(v.file_path != expected[v.id] for _, _, v in loaded):
        raise RuntimeError("源视频版本已变化，无法使用原参数重新生成")
    for source_id, digest in (job.params.get("source_covers") or {}).items():
        cover = derived_dir(s, source_id) / derive.POSTER
        if not cover.is_file() or hashlib.sha256(cover.read_bytes()).hexdigest() != digest:
            raise RuntimeError("源封面已变化，无法使用原参数重新生成")
    sources = [(p, i) for p, i, _ in loaded]
    first_video = loaded[0][2]

    tmp = s.tmp_dir / f"job-{job.id}"
    tmp.mkdir(parents=True, exist_ok=True)
    try:
        out = tmp / "output.mp4"
        match params:
            case ops.RotateParams():
                caps = ctx.manager.capabilities
                supported = caps is not None and not caps.missing("lossless_rotate")
                blocker = ops.lossless_rotation_blocker(params, sources[0][1], supported)
                if blocker is None:
                    ctx.log("仅修改显示方向，无损复制原始流", "info")
                elif params.mode == "auto":
                    ctx.log(f"无法无损旋转，重新编码：{blocker}", "info")
                plan = ops.plan_rotate(params, sources[0], out, display_rotation=supported)
            case ops.TrimParams():
                if params.mode == "fast":
                    index = await timing_index(
                        s,
                        first_video.id,
                        sources[0][0],
                        sources[0][1].video_index,
                        keyframes_only=True,
                        handle=ctx.handle,
                    )
                    duration = sources[0][1].duration
                    snapped: list[tuple[float, float]] = []
                    for segment in params.segments:
                        if segment.start >= duration:
                            raise ops.OpError("剪辑区间超出视频时长")
                        start, end = snap_cut(
                            segment.start, segment.end, index["keyframes"], duration
                        )
                        if end <= start:
                            raise ops.OpError("剪辑区间超出视频时长")
                        snapped.append((start, end))
                    params.segments = [
                        ops.Segment(start=start, end=end) for start, end in merge_spans(snapped)
                    ]
                    _set_job(
                        ctx,
                        job.id,
                        params={
                            **job.params,
                            "requested_edit": job.params["edit"],
                            "edit": params.model_dump(),
                        },
                    )
                if params.mode == "smart":
                    blocker = ops.smart_cut_blocker(sources[0][1])
                    if blocker:
                        ctx.log(f"无法智能剪切，改为精确剪辑：{blocker}", "info")
                        params.mode = "precise"
                        _set_job(
                            ctx,
                            job.id,
                            params={
                                **job.params,
                                "requested_edit": job.params["edit"],
                                "edit": params.model_dump(),
                            },
                        )
                if params.mode == "smart":
                    ctx.set_progress(0, "读取帧索引")
                    index = await timing_index(
                        s,
                        first_video.id,
                        sources[0][0],
                        sources[0][1].video_index,
                        handle=ctx.handle,
                    )
                    plan = ops.plan_smart_trim(
                        params, sources[0], out, tmp, index["frames"], index["keyframes"]
                    )
                    copied = sum(
                        "-c" in args and args[args.index("-c") + 1] == "copy"
                        for args in plan.commands[:-1]
                    )
                    ctx.log(f"智能剪切：{copied} 段直接复制，其余切点附近重新编码", "info")
                else:
                    plan = ops.plan_trim(params, sources[0], out, tmp)
            case ops.MergeParams():
                plan = ops.plan_merge(params, sources, out, tmp)
            case ops.CompositeParams():
                plan, actual = plan_composite(params, sources, out)
                _set_job(ctx, job.id, params={**job.params, "actual_composition": actual})
            case ops.CompressParams():
                plan = ops.plan_compress(params, sources[0], out, tmp)
            case ops.MixedParams():
                plan = ops.plan_mixed(params, sources[0], out, tmp)
            case ops.CropParams():
                plan = ops.plan_crop(params, sources[0], out)
            case ops.SpeedParams():
                plan = ops.plan_speed(params, sources[0], out)
            case ops.MuteParams():
                plan = ops.plan_mute(sources[0], out)
            case ops.RepairParams():
                plan = ops.plan_repair(sources[0], out)
            case ops.ConvertParams():
                plan = ops.plan_convert(params, sources[0], out)
            case ops.ExtractAudioParams():
                plan = ops.plan_extract_audio(params, sources[0], out)
            case ops.EmbedCoverParams():
                cover = derived_dir(s, first_video.id) / derive.POSTER
                if not cover.exists():
                    raise RuntimeError("该视频还没有封面")
                plan = ops.plan_embed_cover(sources[0], cover, out)
            case ops.AudioParams():
                audio_input = (abs_path(s, asset.file_path), asset.stream_index) if asset else None
                measurements: dict[str, Any] = {}
                noise_floor = None
                if params.denoise and sources[0][1].has_audio:
                    ctx.set_progress(0, "测量底噪")
                    noise_floor = await measure_noise_floor(
                        s.ffmpeg,
                        sources[0],
                        tmp,
                        handle=ctx.handle,
                        on_progress=lambda fraction: ctx.set_progress(fraction * 0.15),
                    )
                    if noise_floor is None:
                        ctx.log("原音轨为数字静音，跳过降噪", "warning")
                    else:
                        measurements["noise_floor"] = noise_floor
                measured = None
                if params.normalize:
                    ctx.set_progress(0.15, "测量响度")
                    measured = await measure_loudness(
                        s.ffmpeg,
                        ops.loudness_command(params, sources[0], audio_input, noise_floor),
                        duration=sources[0][1].duration,
                        handle=ctx.handle,
                        on_progress=lambda fraction: ctx.set_progress(0.15 + fraction * 0.15),
                    )
                    if measured is None:
                        ctx.log("无法测量有效响度（如静音），改用单遍动态标准化", "warning")
                    else:
                        measurements["loudness"] = measured
                if measurements:
                    _set_job(ctx, job.id, params={**job.params, **measurements})
                plan = ops.plan_audio(params, sources[0], out, audio_input, measured, noise_floor)
            case ops.SubtitleParams():
                plan = plan_subtitle(
                    params, sources[0], out, tmp, abs_path(s, asset.file_path) if asset else None
                )
            case ops.WatermarkParams():
                plan = plan_watermark(
                    params, sources[0], out, tmp, abs_path(s, asset.file_path) if asset else None
                )
            case ops.AdjustParams():
                plan = plan_adjust(
                    params,
                    sources[0],
                    out,
                    tmp,
                    abs_path(s, asset.file_path) if asset else None,
                    int(asset.meta["dimension"]) if asset else 3,
                )
            case ops.EffectParams():
                plan, actual = plan_effect(params, sources[0], out, tmp)
                _set_job(ctx, job.id, params={**job.params, "actual_effect": actual})
            case ops.AnimationParams():
                plan = plan_animation(params, sources[0], out, tmp)
        result = out.with_suffix("." + plan.ext)
        if "chapters" in job.params and plan.ext in chapters.CONTAINERS:
            snapshot = job.params["chapters"] or {}
            per_source = [
                chapters.combine(
                    info.duration,
                    info.extra.get("chapters") or [],
                    [tuple(mark) for mark in (snapshot.get(video.id) or {}).get("scenes", [])],
                    [tuple(mark) for mark in (snapshot.get(video.id) or {}).get("manual", [])],
                )
                for _, info, video in loaded
            ]
            mapped = chapters.map_chapters(
                params,
                per_source,
                [info.duration for _, info in sources],
                [video.title for _, _, video in loaded],
            )
            if mapped is not None:
                metadata = None
                if mapped:
                    metadata = tmp / "chapters.txt"
                    metadata.write_text(chapters.ffmetadata(mapped), encoding="utf-8")
                plan.commands[-1] = chapters.with_chapters(plan.commands[-1], metadata)
        commands = sdr_commands(plan.commands, sources)
        untreated = [i for _, i in sources if i.dolby_vision_only and not needs_tone_mapping(i)]
        if untreated and any(reencodes_video(args) for args in commands):
            ctx.log(
                "杜比视界 Profile 5 视频没有 HDR10 基础层，当前 FFmpeg 无法正确转换颜色"
                "（需要可用的 libplacebo），重新编码的画面会偏色",
                "warning",
            )
        if commands != plan.commands:
            if any(info.is_hdr for _, info in sources):
                ctx.log("HDR 视频重编码为 BT.709 SDR；无损复制保留原始 HDR", "info")
            if any(info.interlaced for _, info in sources):
                ctx.log("隔行扫描视频重编码时去隔行；无损复制保留原始场序", "info")
        plan.commands = commands

        n = len(plan.commands)
        ctx.check_canceled()
        label = ops.OP_LABELS.get(params.op, params.op)
        ctx.set_progress(0, f"{label}（{n} 步）")

        def cb(fraction: float) -> None:
            ctx.set_progress(fraction * 0.96)

        encoding = await ctx.manager.encoding.run(
            plan.commands,
            s.encoder,
            duration=plan.duration,
            on_progress=cb,
            handle=ctx.handle,
            cwd=plan.cwd,
            target_bytes=plan.target_bytes,
            compression_source=sources[0][1] if isinstance(params, ops.CompressParams) else None,
        )
        with ctx.db() as db:
            stored = db.get(Job, job.id)
            if stored:
                stored.params = {**stored.params, "encoding": encoding}
                db.commit()
        if encoding["fallback"]:
            ctx.log(f"硬件编码失败，已回退软件编码：{encoding['fallback']}", "warning")
        ctx.set_progress(0.96, "校验输出")
        final_command = plan.commands[-1]
        audio_output = isinstance(params, ops.ExtractAudioParams)
        expect_audio = "-an" not in final_command and (
            audio_output
            or (
                ("-c:a" in final_command or "-c" in final_command)
                and any(info.has_audio for _, info in sources)
            )
            or isinstance(params, ops.AudioParams)
            and params.mode != "adjust"
        )
        await validate_output(
            s.ffmpeg,
            s.ffprobe,
            result,
            expected_duration=plan.duration,
            video=not audio_output,
            audio=expect_audio,
            handle=ctx.handle,
        )
        if isinstance(params, ops.CompressParams) and params.measure_quality:
            caps = ctx.manager.capabilities
            name = quality_metric(caps.filters if caps else None)
            ctx.set_progress(0.96, "评估画质")
            try:
                measured = await measure_quality(
                    s.ffmpeg,
                    (result, await probe(s.ffprobe, str(result), ctx.handle)),
                    sources[0],
                    name,
                    handle=ctx.handle,
                )
            except FFmpegOperationalError:
                raise
            except FFmpegError as error:
                ctx.log(f"画质评估失败：{str(error)[-500:]}", "warning")
            else:
                if measured:
                    _set_job(ctx, job.id, params={**job.params, "quality": measured})
                    label = "VMAF" if measured["metric"] == "vmaf" else "SSIM"
                    ctx.log(f"画质评估：{label} {measured['score']}", "info")
        ctx.set_progress(0.97, "保存结果")
        await ctx.handle.checkpoint()

        if isinstance(params, (ops.ExtractAudioParams, ops.AnimationParams)):
            dest = s.exports_dir / f"{job.id}{result.suffix}"
            await move_output(
                result,
                dest,
                handle=ctx.handle,
                on_progress=lambda fraction: ctx.set_progress(0.97 + fraction * 0.02),
            )
            name = f"{stem_of(output.get('title') or first_video.title)}{result.suffix}"
            with ctx.db() as db:
                stored = db.get(Job, job.id)
                if stored:
                    extra: dict[str, Any] = {"name": name}
                    if isinstance(params, ops.AnimationParams):
                        extra["actual_range"] = {
                            "start": params.start,
                            "end": min(params.end, sources[0][1].duration),
                        }
                    stored.params = {**stored.params, **extra}
                    stored.result_file = rel_path(s, dest)
                    db.commit()
            return

        provenance = [
            {"id": v.id, "title": v.title, "file_path": v.file_path, "size": v.size}
            for _, _, v in loaded
        ]
        if isinstance(params, ops.EmbedCoverParams):
            provenance[0]["cover_sha256"] = hashlib.sha256(cover.read_bytes()).hexdigest()
        # Replays always create a new output, including embedded covers.
        # A cover chosen from a frame follows that frame through the edit.
        cover_time = (
            chapters.map_time(params, first_video.cover_time, [i.duration for _, i in sources])
            if first_video.cover_time is not None
            else None
        )
        if (
            (replace or isinstance(params, ops.EmbedCoverParams))
            and not isinstance(params, (ops.MergeParams, ops.CompositeParams))
            and not job.params.get("history_replay")
        ):
            new_id_ = await _replace_with_backup(
                ctx, first_video, result, params, provenance, cover_time
            )
        else:
            new_id_ = await _store_new(
                ctx,
                first_video,
                result,
                params,
                output.get("title"),
                provenance,
                output.get("storage_id"),
                cover_time,
            )
        _set_job(ctx, job.id, result_video_id=new_id_)
        ingest_params: dict[str, Any] = {}
        if (
            isinstance(params, ops.MergeParams)
            and params.delete_sources
            and not job.params.get("history_replay")
        ):
            ingest_params["merge_sources_to_trash"] = provenance
        ctx.manager.submit_from_worker("ingest", ingest_params, [new_id_], reservation_from=job.id)
    finally:
        await asyncio.to_thread(shutil.rmtree, tmp, ignore_errors=True)


def _set_job(ctx: JobContext, job_id: str, **fields: object) -> None:
    with ctx.db() as db:
        job = db.get(Job, job_id)
        if job is None:
            return
        for k, v in fields.items():
            setattr(job, k, v)
        db.commit()


async def _store_new(
    ctx: JobContext,
    source: Video,
    result: Path,
    params: ops.EditParams,
    title: str | None,
    provenance: list[dict[str, Any]],
    storage_id: str | None = None,
    cover_time: float | None = None,
) -> str:
    s = ctx.settings
    vid = new_id()
    dest = library_root(s, storage_id or s.storage_default) / f"{vid}{result.suffix}"
    await move_output(
        result,
        dest,
        handle=ctx.handle,
        on_progress=lambda fraction: ctx.set_progress(0.97 + fraction * 0.02),
    )
    label = ops.OP_LABELS.get(params.op, params.op)
    with ctx.db() as db:
        db.connection().exec_driver_sql("BEGIN IMMEDIATE")
        src = db.get(Video, source.id)
        video = Video(
            id=vid,
            title=(title or f"{source.title} ({label})")[:255],
            description=source.description,
            original_name=f"{stem_of(source.original_name or source.title)}_{params.op}"
            f"{result.suffix}",
            file_path=rel_path(s, dest),
            folder_id=source.folder_id,
            size=dest.stat().st_size,
            status="processing",
            source_video_id=source.id,
            edit_params=params.model_dump(),
            edited_at=utcnow(),
            edit_sources=provenance,
            cover_time=cover_time,
        )
        if src is not None:
            video.tags = list(src.tags)
        metadata_source = src or source
        video.captured_at = metadata_source.captured_at
        # An uploaded cover image is kept as is; ingest then leaves it in place.
        poster = derived_dir(s, source.id) / derive.POSTER
        custom_cover = bool((metadata_source.meta or {}).get("custom_cover")) and poster.is_file()
        if custom_cover:
            shutil.copy2(poster, derived_dir(s, vid) / derive.POSTER)
        video.meta = {**(metadata_source.meta or {}), "custom_cover": custom_cover}
        video.metadata_overrides = dict(metadata_source.metadata_overrides or {})
        video.custom_fields = dict(metadata_source.custom_fields or {})
        if location_of(video.file_path) == "s3":
            from ..object_library import reserve_original

            reserve_original(db, s, dest.name)
        db.add(video)
        db.commit()
    return vid


async def _replace_with_backup(
    ctx: JobContext,
    source: Video,
    result: Path,
    params: ops.EditParams,
    provenance: list[dict[str, Any]],
    cover_time: float | None = None,
) -> str:
    """Swap the edited file into the existing video; the old file goes to the trash
    as a separate video so it can still be restored."""
    s = ctx.settings
    location_id = location_of(source.file_path)
    # Object keys must be server-allocated, unguessable identifiers.
    suffix = new_id() if location_id == "s3" else new_id()[:8]
    new_file = library_root(s, location_id) / f"{source.id}-{suffix}{result.suffix}"
    await move_output(
        result,
        new_file,
        handle=ctx.handle,
        on_progress=lambda fraction: ctx.set_progress(0.97 + fraction * 0.02),
    )
    with ctx.db() as db:
        db.connection().exec_driver_sql("BEGIN IMMEDIATE")
        video = db.get(Video, source.id)
        if video is None:
            new_file.unlink(missing_ok=True)
            raise RuntimeError("源视频已被删除")
        if video.file_path != source.file_path:
            new_file.unlink(missing_ok=True)
            raise RuntimeError("源视频已被其他任务修改，请重新提交")
        backup = Video(
            title=f"{video.title} (编辑前)"[:255],
            description=video.description,
            original_name=video.original_name,
            file_path=video.file_path,
            folder_id=video.folder_id,
            size=video.size,
            status=video.status,
            error=video.error,
            duration=video.duration,
            width=video.width,
            height=video.height,
            fps=video.fps,
            bitrate=video.bitrate,
            container=video.container,
            video_codec=video.video_codec,
            audio_codec=video.audio_codec,
            deleted_at=utcnow(),
            source_video_id=video.source_video_id,
            edit_params=video.edit_params,
            edited_at=video.edited_at,
            edit_sources=video.edit_sources,
            rating=video.rating,
            favorite=video.favorite,
            cover_time=video.cover_time,
            asset_version=video.asset_version,
            meta=video.meta,
            captured_at=video.captured_at,
            metadata_overrides=dict(video.metadata_overrides or {}),
            custom_fields=dict(video.custom_fields or {}),
        )
        backup.tags = list(video.tags)
        db.add(backup)
        db.flush()
        # The original is unchanged: retain its assets instead of ingesting it again.
        old_assets = derived_dir(s, video.id)
        backup_assets = derived_dir(s, backup.id)
        for filename, flag in (
            (derive.POSTER, "has_poster"),
            (derive.PREVIEW, "has_preview"),
            (derive.SPRITE, "has_sprite"),
        ):
            asset = old_assets / filename
            if asset.is_file():
                shutil.copy2(asset, backup_assets / filename)
                setattr(backup, flag, True)
        old_vtt = old_assets / derive.VTT
        if old_vtt.is_file():
            (backup_assets / derive.VTT).write_text(
                old_vtt.read_text().replace(
                    f"/api/videos/{video.id}/", f"/api/videos/{backup.id}/"
                ),
                newline="\n",
            )
        if video.playable_path:
            old_copy = abs_path(s, video.playable_path)
            if old_copy.is_file():
                backup_copy = backup_assets / derive.PLAYABLE
                try:
                    backup_copy.hardlink_to(old_copy)
                except OSError:
                    shutil.copy2(old_copy, backup_copy)
                backup.playable_path = rel_path(s, backup_copy)
        video.source_video_id = backup.id
        video.edit_params = params.model_dump()
        video.edited_at = utcnow()
        video.edit_sources = [{**provenance[0], "id": backup.id}]
        video.cover_time = cover_time
        old_playable = video.playable_path
        video.file_path = rel_path(s, new_file)
        if location_id == "s3":
            from ..object_library import reserve_original

            reserve_original(db, s, new_file.name)
        video.playable_path = None
        video.size = new_file.stat().st_size
        video.status = "processing"
        video.has_preview = video.has_sprite = False
        video.asset_version += 1
        db.commit()
    if old_playable:
        abs_path(s, old_playable).unlink(missing_ok=True)
    return source.id


async def scenes(ctx: JobContext, job: Job) -> None:
    params = SceneParams.model_validate(job.params)
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    signature = source_signature(source)
    if video.asset_version != job.params["asset_version"] or signature != job.params["signature"]:
        raise RuntimeError("源视频已变化，请重新提交场景检测")
    temp = ctx.settings.tmp_dir / f"job-{job.id}"
    temp.mkdir(parents=True, exist_ok=True)
    try:
        cuts = await detect_scenes(
            ctx.settings.ffmpeg,
            source,
            info,
            params,
            temp,
            handle=ctx.handle,
            on_progress=ctx.stage(0, 1, "检测镜头切换"),
        )
        ctx.check_canceled()
        with ctx.db() as db:
            current = db.get(Video, video.id)
            if (
                current is None
                or current.deleted_at
                or current.asset_version != video.asset_version
                or source_signature(source) != signature
            ):
                raise RuntimeError("源视频已变化，检测结果未保存")
            analysis = db.get(SceneAnalysis, video.id)
            if analysis is None:
                analysis = SceneAnalysis(video_id=video.id)
                db.add(analysis)
            analysis.asset_version, analysis.signature = video.asset_version, signature
            analysis.threshold, analysis.min_interval = params.threshold, params.min_interval
            analysis.duration, analysis.cuts, analysis.detected_at = info.duration, cuts, utcnow()
            db.commit()
        ctx.set_progress(1, f"已检测 {len(cuts)} 个切点、{len(cuts) + 1} 个章节")
    finally:
        await asyncio.to_thread(shutil.rmtree, temp, ignore_errors=True)


async def hls(ctx: JobContext, job: Job) -> None:
    from ..api.hls import check_budget
    from ..media.hls import estimated_bytes, generate
    from ..models import HlsPackage

    settings = ctx.settings
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    sig = source_signature(source)
    if not settings.hls_enabled or sig != job.params["signature"]:
        raise RuntimeError("HLS 已关闭或源文件已变化，请重新提交")
    with ctx.db() as db:
        check_budget(db, settings, estimated_bytes(info), job.id)
    temp = settings.tmp_dir / f"job-{job.id}"
    target = settings.derived_dir / video.id / "hls" / job.id
    temp.mkdir(parents=True, exist_ok=True)
    committed = False
    old_generation = None
    try:
        index = await timing_index(
            settings, video.id, source, info.video_index, keyframes_only=True, handle=ctx.handle
        )
        renditions = await generate(
            settings.ffmpeg,
            settings.ffprobe,
            source,
            info,
            temp / "hls",
            handle=ctx.handle,
            on_progress=ctx.stage(0, 1, "生成 HLS 清晰度"),
            encoding=ctx.manager.encoding,
            encoder=settings.encoder,
            keyframes=index["keyframes"],
        )
        ctx.check_canceled()
        size = sum(p.stat().st_size for p in (temp / "hls").rglob("*") if p.is_file())
        with ctx.db() as db:
            current = db.get(Video, video.id)
            if (
                not settings.hls_enabled
                or current is None
                or current.deleted_at
                or current.file_path != video.file_path
                or source_signature(source) != sig
            ):
                raise RuntimeError("HLS 已关闭或源文件已变化，生成结果未保存")
            # Publication renames the generated directory; its bytes are already
            # accounted for by disk free space, but still count toward the cache cap.
            check_budget(db, settings, size, job.id, disk_required=0)
            package = db.get(HlsPackage, video.id)
            if package is None:
                package = HlsPackage(video_id=video.id)
                db.add(package)
            else:
                old_generation = package.generation
            target.parent.mkdir(parents=True, exist_ok=True)
            (temp / "hls").rename(target)
            package.generation, package.signature = job.id, sig
            package.renditions, package.size, package.created_at = renditions, size, utcnow()
            db.commit()
            committed = True
        if (
            old_generation
            and old_generation != job.id
            and re.fullmatch(r"[a-f0-9]{32}", old_generation)
        ):
            await asyncio.to_thread(
                shutil.rmtree, target.parent / old_generation, ignore_errors=True
            )
        ctx.set_progress(1, "HLS 已就绪")
    finally:
        await asyncio.to_thread(shutil.rmtree, temp, ignore_errors=True)
        if not committed:
            await asyncio.to_thread(shutil.rmtree, target, ignore_errors=True)


async def playable(ctx: JobContext, job: Job) -> None:
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    sig = source_signature(source)
    if sig != job.params["signature"]:
        raise RuntimeError("源视频已变化，请重新生成播放缓存")
    temp = ctx.settings.tmp_dir / f"job-{job.id}"
    temp.mkdir(parents=True, exist_ok=True)
    hevc = job.params.get("variant") == "hevc"
    if hevc and not info.hevc_remuxable:
        raise RuntimeError("源视频不是可直接播放的 HEVC，请生成 H.264 播放缓存")
    # HEVC remuxes are not playable-* files: startup cleanup only knows playable_path.
    name = f"hevc-{job.id}.mp4" if hevc else f"playable-{job.id}.mp4"
    target = derived_dir(ctx.settings, video.id) / name
    committed = False
    try:
        encoding: dict[str, object] | None = None
        if hevc:
            await derive.make_hevc_playable(
                ctx.settings.ffmpeg,
                source,
                info,
                temp / derive.PLAYABLE,
                ctx.handle,
                ctx.stage(0, 1, "封装为 HEVC MP4"),
            )
        else:
            encoding = await derive.make_playable(
                ctx.settings.ffmpeg,
                source,
                info,
                temp / derive.PLAYABLE,
                ctx.handle,
                ctx.stage(0, 1, "转码为浏览器可播放格式"),
                encoding=ctx.manager.encoding,
                encoder=ctx.settings.encoder,
            )
        ctx.check_canceled()
        with ctx.db() as db:
            db.connection().exec_driver_sql("BEGIN IMMEDIATE")
            current = db.get(Video, video.id)
            if (
                current is None
                or current.deleted_at
                or current.status != "ready"
                or current.file_path != video.file_path
                or source_signature(source) != sig
            ):
                raise RuntimeError("源视频已变化，播放缓存未保存")
            # The completed copy is renamed on the same filesystem.
            check_budget(db, ctx.settings, 0, exclude_job=job.id)
            meta = current.meta or {}
            recorded = meta.get(HEVC_PATH) if hevc else current.playable_path
            old = abs_path(ctx.settings, recorded) if recorded else None
            (temp / derive.PLAYABLE).rename(target)
            if hevc:
                current.meta = {
                    **meta,
                    HEVC_PATH: rel_path(ctx.settings, target),
                    HEVC_SIGNATURE: sig,
                }
            else:
                current.playable_path = rel_path(ctx.settings, target)
                current.meta = {**meta, "playable_signature": sig}
            current.asset_version += 1
            stored = db.get(Job, job.id)
            if stored:
                stored.params = {**stored.params, "playable_encoding": encoding}
            db.commit()
            committed = True
        remove_copy(ctx.settings, video.id, old)
        ctx.set_progress(1, "播放缓存已就绪")
    finally:
        await asyncio.to_thread(shutil.rmtree, temp, ignore_errors=True)
        if not committed:
            target.unlink(missing_ok=True)


async def sprite(ctx: JobContext, job: Job) -> None:
    """Regenerate only the scrubbing sprite and its WebVTT for a ready video."""
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    sig = source_signature(source)
    temp = ctx.settings.tmp_dir / f"job-{job.id}"
    temp.mkdir(parents=True, exist_ok=True)
    try:
        await derive.make_sprite(
            ctx.settings.ffmpeg,
            source,
            info,
            temp,
            ctx.handle,
            ctx.stage(0, 1, "生成进度条缩略图"),
            ffprobe=ctx.settings.ffprobe,
        )
        ctx.check_canceled()
        with ctx.db() as db:
            db.connection().exec_driver_sql("BEGIN IMMEDIATE")
            current = db.get(Video, video.id)
            if (
                current is None
                or current.deleted_at
                or current.status != "ready"
                or current.file_path != video.file_path
                or source_signature(source) != sig
            ):
                raise RuntimeError("源视频已变化，缩略图未保存")
            # A separate counter busts caches without invalidating analyses keyed
            # on asset_version (scenes, fingerprints).
            meta = current.meta or {}
            sprite_version = int(meta.get("sprite_version", 0)) + 1
            url = (
                f"/api/videos/{video.id}/{derive.SPRITE}"
                f"?v={current.asset_version}&s={sprite_version}"
            )
            vtt = (temp / derive.VTT).read_text().replace(derive.SPRITE, url)
            (temp / derive.VTT).write_text(vtt, newline="\n")
            out = derived_dir(ctx.settings, video.id)
            (temp / derive.SPRITE).replace(out / derive.SPRITE)
            (temp / derive.VTT).replace(out / derive.VTT)
            current.meta = {**meta, "sprite_version": sprite_version}
            current.has_sprite = True
            db.commit()
        await _waveform(ctx, video.id, source, info)
        ctx.set_progress(1, "缩略图已更新")
    finally:
        await asyncio.to_thread(shutil.rmtree, temp, ignore_errors=True)


async def probe_media(ctx: JobContext, job: Job) -> None:
    """Re-probe a ready video and merge the stream details into its metadata."""
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    ctx.check_canceled()
    with ctx.db() as db:
        db.connection().exec_driver_sql("BEGIN IMMEDIATE")
        current = db.get(Video, video.id)
        if current is None or current.deleted_at or current.file_path != video.file_path:
            raise RuntimeError("源视频已变化，媒体信息未保存")
        # Only probe-derived keys change; columns and derived assets stay as ingested.
        current.meta = {**(current.meta or {}), **info.to_meta()}
        db.commit()
    ctx.set_progress(1, "媒体信息已更新")


async def original_cache(ctx: JobContext, job: Job) -> None:
    """The manager has already fetched and pinned the original; confirm it."""
    from ..object_library import cache_valid

    with ctx.db() as db:
        video = db.get(Video, job.video_ids[0])
        if video is None:
            raise RuntimeError("视频已被删除")
        path = video.file_path
    ref = ctx.settings.s3_objects.get(path)
    if ref is not None and not cache_valid(abs_path(ctx.settings, path), ref):
        raise RuntimeError("原视频本地副本校验失败")
    ctx.set_progress(1, "原视频已保存到本地")


async def integrity(ctx: JobContext, job: Job) -> None:
    """Full decode of a video; the report is kept in its metadata for this file version."""
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    sig = source_signature(source)
    report = await check_integrity(
        ctx.settings.ffmpeg, source, info, ctx.handle, ctx.stage(0, 1, "完整解码检查")
    )
    ctx.check_canceled()
    with ctx.db() as db:
        db.connection().exec_driver_sql("BEGIN IMMEDIATE")
        current = db.get(Video, video.id)
        if (
            current is None
            or current.file_path != video.file_path
            or source_signature(source) != sig
        ):
            raise RuntimeError("源视频已变化，检查结果未保存")
        current.meta = {
            **(current.meta or {}),
            "integrity": {**report, "signature": sig, "checked_at": utcnow().isoformat()},
        }
        db.commit()
    errors = report["errors"]
    if ctx.settings.prebuild_timing and job.priority == 0 and not errors and not report["aborted"]:
        ctx.set_progress(1, "预建帧索引")
        try:
            await timing_index(ctx.settings, video.id, source, info.video_index, handle=ctx.handle)
        except (FFmpegError, OSError, RuntimeError, ValueError) as exc:
            ctx.log(f"预建帧索引失败：{exc}", "warning")
    ctx.set_progress(1, f"发现 {errors} 处解码错误" if errors else "未发现解码错误")


async def analyse_media(ctx: JobContext, job: Job) -> None:
    """Black bar or silence detection; the result is stored in the job parameters."""
    source, info, video = (await _load_sources(ctx, job.video_ids))[0]
    if source_signature(source) != job.params["signature"]:
        raise RuntimeError("源视频已变化，请重新检测")
    kind = job.params["analysis"]
    result: dict[str, Any]
    if kind == "crop":
        progress = ctx.stage(0, 1, "检测黑边")
        crop = await detect_crop(ctx.settings.ffmpeg, source, info, ctx.handle, progress)
        result = {"crop": crop, "width": info.width, "height": info.height}
    else:
        if info.audio_index is None:
            raise ops.OpError("该视频没有音轨")
        silences = await detect_silence(
            ctx.settings.ffmpeg,
            source,
            info,
            noise_db=job.params["noise_db"],
            min_duration=job.params["min_duration"],
            handle=ctx.handle,
            on_progress=ctx.stage(0, 1, "检测静音"),
        )
        segments = keep_segments(silences, info.duration, job.params["padding"])
        if len(segments) > MAX_SEGMENTS:
            raise ops.OpError(f"保留片段超过 {MAX_SEGMENTS} 个，请增大最短静音时长或降低静音阈值")
        result = {
            "silences": [{"start": round(s, 3), "end": round(e, 3)} for s, e in silences],
            "segments": segments,
            "duration": info.duration,
        }
    ctx.check_canceled()
    _set_job(ctx, job.id, params={**job.params, "result": result})
    ctx.set_progress(1, "检测完成")


HANDLERS: dict[str, Handler] = {
    "analysis": analyse_media,
    "integrity": integrity,
    "original_cache": original_cache,
    "link_import": link_import,
    "ingest": ingest,
    "scenes": scenes,
    "hls": hls,
    "playable": playable,
    "sprite": sprite,
    "probe": probe_media,
    "transcribe": transcribe,
    "vision_index": index_vision,
    "ai_analyze": analyse_ai,
    "edit": edit,
    "duplicates": duplicates,
}
