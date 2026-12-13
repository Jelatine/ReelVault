"""Per-process playback metrics with fixed label cardinality."""

from time import perf_counter

from prometheus_client import CollectorRegistry, Gauge, Histogram, generate_latest
from starlette.types import ASGIApp, Receive, Scope, Send

registry = CollectorRegistry()
buckets = (0.001, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1, 5)
active = Gauge("reelvault_stream_active", "Active video responses", ["server"], registry=registry)
cancel = Histogram(
    "reelvault_stream_cleanup_seconds",
    "From observed disconnect or eviction to stream cleanup",
    ["server"],
    buckets=buckets,
    registry=registry,
)
first_chunk = Histogram(
    "reelvault_rust_first_chunk_seconds",
    "Time to first completed body write",
    buckets=buckets,
    registry=registry,
)
media_io = Histogram(
    "reelvault_rust_io_seconds",
    "Successful read or sendfile time including sendfile backpressure",
    buckets=buckets,
    registry=registry,
)
transfer_time = Histogram(
    "reelvault_rust_transfer_seconds",
    "Body transfer through last successful write",
    buckets=buckets,
    registry=registry,
)
latency = Histogram(
    "reelvault_api_seconds",
    "API response duration excluding video streams",
    buckets=buckets,
    registry=registry,
)


def render() -> str:
    return generate_latest(registry).decode()


class PlaybackMetrics:
    def __init__(self, app: ASGIApp):
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http" or not scope["path"].startswith("/api/"):
            await self.app(scope, receive, send)
            return
        if scope["path"].endswith("/stream"):
            with active.labels("fastapi").track_inprogress():
                await self.app(scope, receive, send)
            return
        start = perf_counter()
        try:
            await self.app(scope, receive, send)
        finally:
            latency.observe(perf_counter() - start)
