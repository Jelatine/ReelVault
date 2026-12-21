from __future__ import annotations

import os
import re
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, Field, field_validator, model_validator
from pydantic_settings import (
    BaseSettings,
    JsonConfigSettingsSource,
    PydanticBaseSettingsSource,
    SettingsConfigDict,
)

PACKAGE_DIR = Path(__file__).resolve().parent


class StorageRoot(BaseModel):
    name: str = Field(min_length=1, max_length=128)
    path: Path

    @field_validator("path")
    @classmethod
    def absolute_path(cls, value: Path) -> Path:
        if not value.is_absolute():
            raise ValueError("Storage path must be absolute")
        return value


class Settings(BaseSettings):
    """Runtime configuration, read from REELVAULT_* environment variables."""

    model_config = SettingsConfigDict(
        env_prefix="REELVAULT_",
        env_file=".env",
        extra="ignore",
        env_nested_delimiter="__",
    )

    @classmethod
    def settings_customise_sources(
        cls,
        settings_cls: type[BaseSettings],
        init_settings: PydanticBaseSettingsSource,
        env_settings: PydanticBaseSettingsSource,
        dotenv_settings: PydanticBaseSettingsSource,
        file_secret_settings: PydanticBaseSettingsSource,
    ) -> tuple[PydanticBaseSettingsSource, ...]:
        return (
            init_settings,
            env_settings,
            dotenv_settings,
            JsonConfigSettingsSource(
                settings_cls, json_file=os.environ.get("REELVAULT_CONFIG_FILE")
            ),
            file_secret_settings,
        )

    data_dir: Path = Path("./data")
    storage_locations: dict[str, StorageRoot] = Field(default_factory=dict)
    storage_default: str = "local"

    @field_validator("storage_default", mode="before")
    @classmethod
    def local_default(cls, value: object) -> object:
        # A legacy default must not prevent access to the rest of the library.
        return "local" if value == "s3" else value

    @model_validator(mode="after")
    def valid_storage_registry(self) -> Settings:
        if len(self.storage_locations) > 32 or any(
            not re.fullmatch(r"[a-f0-9]{32}", key) for key in self.storage_locations
        ):
            raise ValueError("Invalid storage location identifiers")
        if self.storage_default != "local" and self.storage_default not in self.storage_locations:
            raise ValueError("Default storage location is not registered")
        return self

    host: str = "0.0.0.0"
    port: int = 34123
    local_media: bool = True
    local_player: str = ""
    media_port: int = Field(0, ge=0, le=65535)
    media_lan: bool = False
    media_proxy: bool = False

    # Initial admin account. When unset, the first visitor is asked to create one.
    admin_user: str | None = None
    admin_password: str | None = None

    # Number of concurrent ffmpeg jobs.
    workers: int = Field(2, ge=1, le=32)
    # CPU niceness of job subprocesses (ffmpeg etc.), so pages and playback stay
    # responsive while encoding; Windows uses below-normal priority. 0 disables.
    job_nice: int = Field(10, ge=0, le=19)
    # Inactivity, not total encoding time. Paused time is excluded; 0 disables.
    ffmpeg_stall_timeout: int = Field(600, ge=0, le=86400)
    # Per-codec/filter thread hint; 0 lets FFmpeg choose automatically.
    ffmpeg_threads: int = Field(0, ge=0, le=256)
    edit_priority: bool = True
    ffmpeg_hardware_scale: bool = False
    ffmpeg_hardware_workers: int = Field(2, ge=1, le=32)
    webdav_enabled: bool = Field(False, exclude=True)
    webdav_token_hash: str = Field("", repr=False, exclude=True, pattern=r"^([a-f0-9]{64})?$")
    encoder: Literal["software", "auto", "videotoolbox", "qsv", "vaapi", "nvenc"] = "auto"
    hls_enabled: bool = False
    playable_eager_max_mb: int = Field(256, ge=0, le=102400)
    # Fully decode new videos in a low-priority job to find corrupt files.
    integrity_check: bool = True
    prebuild_timing: bool = False
    # Interlaced sources: one frame per frame, or per field (double rate, smoother).
    deinterlace_mode: Literal["frame", "field"] = "frame"
    hls_min_size_mb: int = Field(256, ge=0, le=102400)
    hls_max_cache_gb: int = Field(20, ge=1, le=1024)
    storage_warning_mb: int = Field(1024, ge=0, le=1048576)
    storage_warning_percent: int = Field(5, ge=0, le=100)
    vaapi_device: str = "/dev/dri/renderD128"

    # Session lifetime without "remember me" (sliding, in hours).
    session_idle_hours: int = 12
    # Session lifetime with "remember me" (sliding, in days).
    remember_days: int = 30
    # Rotate remembered tokens after this many days.
    token_rotate_days: int = 7
    # Mark cookies Secure (enable when served over HTTPS).
    secure_cookies: bool = False

    # Login rate limiting per client IP.
    login_max_failures: int = 5
    login_lock_minutes: int = 5
    audit_retention_days: int = Field(90, ge=1, le=3650)
    audit_max_events: int = Field(10000, ge=100, le=1000000)
    metrics_token: str = Field("", repr=False, exclude=True)

    @field_validator("metrics_token")
    @classmethod
    def valid_metrics_token(cls, value: str) -> str:
        if value and (not 32 <= len(value) <= 256 or any(not 33 <= ord(c) <= 126 for c in value)):
            raise ValueError(
                "Metrics token requires 32-256 printable ASCII characters, without spaces"
            )
        return value

    # Directory holding the built frontend; auto-detected when unset.
    static_dir: Path | None = None
    # Optional directory that can be scanned to import existing videos.
    import_dir: Path | None = None
    ffmpeg: str = "ffmpeg"
    ffprobe: str = "ffprobe"

    upload_chunk_size: int = 8 * 1024 * 1024
    audio_upload_max_mb: int = Field(128, ge=1, le=2048)
    # Zero disables automatic permanent deletion.
    trash_retention_days: int = Field(30, ge=0)

    @property
    def library_dir(self) -> Path:
        return self.data_dir / "library"

    @property
    def derived_dir(self) -> Path:
        return self.data_dir / "derived"

    @property
    def tmp_dir(self) -> Path:
        return self.data_dir / "tmp"

    @property
    def exports_dir(self) -> Path:
        return self.data_dir / "exports"

    @property
    def assets_dir(self) -> Path:
        return self.data_dir / "assets"

    @property
    def db_path(self) -> Path:
        return self.data_dir / "reelvault.db"

    def ensure_dirs(self) -> None:
        for d in (
            self.library_dir,
            self.derived_dir,
            self.tmp_dir,
            self.exports_dir,
            self.assets_dir,
        ):
            d.mkdir(parents=True, exist_ok=True)

    def resolve_static_dir(self) -> Path | None:
        candidates = [self.static_dir] if self.static_dir else []
        candidates += [PACKAGE_DIR / "static", PACKAGE_DIR.parent.parent / "frontend" / "dist"]
        for c in candidates:
            if c and (c / "index.html").is_file():
                return c
        return None
