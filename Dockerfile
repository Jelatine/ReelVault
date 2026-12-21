# syntax=docker/dockerfile:1

# ---- frontend ----
FROM node:22-slim AS web
WORKDIR /web
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend/ ./
RUN npm run build

# ---- rust server ----
FROM rust:1-bookworm AS server
WORKDIR /server
COPY server/Cargo.toml server/Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --locked --release && rm -rf src
COPY server/src ./src
COPY server/resources ./resources
RUN touch src/main.rs && cargo build --locked --release

# ---- runtime ----
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl ffmpeg fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=server /server/target/release/reelvault /app/reelvault
COPY --from=server /server/resources /app/resources
COPY --from=web /web/dist /app/static

RUN useradd --system --uid 1000 --home /data reelvault \
    && mkdir -p /data && chown reelvault:reelvault /data
USER reelvault

ENV REELVAULT_DATA_DIR=/data \
    REELVAULT_STATIC_DIR=/app/static \
    REELVAULT_HOST=0.0.0.0 \
    REELVAULT_PORT=34123
VOLUME /data
EXPOSE 34123
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s \
    CMD curl -fsS http://127.0.0.1:34123/healthz || exit 1
ENTRYPOINT ["/app/reelvault"]
