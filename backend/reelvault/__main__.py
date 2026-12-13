from __future__ import annotations

import logging

import uvicorn

from .config import Settings
from .main import create_app


def main() -> None:
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    settings = Settings()
    app = create_app(settings)
    config = uvicorn.Config(
        app,
        host=settings.host,
        port=settings.port,
        proxy_headers=True,
        forwarded_allow_ips="*",
        log_level="info",
        # Open /jobs/events streams and video playback never close on their own;
        # without a limit, shutdown waits on them until the browser tab is closed.
        timeout_graceful_shutdown=5,
    )
    server = uvicorn.Server(config)
    server.run()


if __name__ == "__main__":
    main()
