# syntax=docker/dockerfile:1

# ---- frontend ----
FROM node:26-slim AS web
WORKDIR /web
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend/ ./
RUN npm run build

# ---- abi3 native extension ----
FROM rust:1-bookworm AS native
WORKDIR /native
COPY native/ ./
RUN PYO3_NO_PYTHON=1 cargo build --locked --release

# ---- runtime ----
FROM python:3.15-slim-bookworm
ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    UV_COMPILE_BYTECODE=1 \
    UV_LINK_MODE=copy \
    UV_PYTHON_DOWNLOADS=never

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg fonts-dejavu-core fonts-noto-cjk \
    && rm -rf /var/lib/apt/lists/*
COPY --from=ghcr.io/astral-sh/uv:latest /uv /usr/local/bin/uv

WORKDIR /app
COPY backend/pyproject.toml backend/uv.lock ./
RUN uv sync --frozen --no-dev --no-install-project
COPY backend/reelvault ./reelvault
RUN uv sync --frozen --no-dev
COPY --from=native /native/target/release/libreelvault_native.so /app/.venv/lib/python3.12/site-packages/reelvault_native.abi3.so
RUN .venv/bin/python -c "import reelvault_native; assert reelvault_native.serve_media"
COPY --from=web /web/dist ./reelvault/static

RUN useradd --system --uid 1000 --home /data reelvault \
    && mkdir -p /data && chown reelvault:reelvault /data
USER reelvault

ENV PATH=/app/.venv/bin:$PATH \
    REELVAULT_IN_DOCKER=1 \
    REELVAULT_DATA_DIR=/data \
    REELVAULT_PORT=34123
VOLUME /data
EXPOSE 34123
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s \
    CMD python -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:34123/healthz')"
CMD ["reelvault"]
