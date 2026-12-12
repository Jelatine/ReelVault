"""Measure authenticated requests and SQL time on a temporary 10,000-video library."""

import json
import platform
import statistics
import tempfile
import time
from pathlib import Path

from fastapi.testclient import TestClient
from sqlalchemy import event, insert

from reelvault.config import Settings
from reelvault.main import create_app
from reelvault.models import Video
from tests.conftest import HEADERS, PASSWORD, USER, login


def measure(client, url):
    engine = client.app.state.engine
    sql = []

    def before(conn, *_):
        conn.info["start"] = time.perf_counter()

    def after(conn, *_):
        sql.append((time.perf_counter() - conn.info["start"]) * 1000)

    client.get(url).raise_for_status()
    elapsed = []
    db = []
    event.listen(engine, "before_cursor_execute", before)
    event.listen(engine, "after_cursor_execute", after)
    try:
        for _ in range(25):
            sql.clear()
            start = time.perf_counter()
            response = client.get(url)
            elapsed.append((time.perf_counter() - start) * 1000)
            response.raise_for_status()
            db.append(sum(sql))
    finally:
        event.remove(engine, "before_cursor_execute", before)
        event.remove(engine, "after_cursor_execute", after)
    return {
        "median_ms": statistics.median(elapsed),
        "median_sql_execute_ms": statistics.median(db),
        "elapsed_ms": elapsed,
        "sql_execute_ms": db,
    }


def benchmark(root):
    settings = Settings(
        data_dir=root,
        admin_user=USER,
        admin_password=PASSWORD,
        update_check=False,
        encoder="software",
        integrity_check=False,
    )
    with TestClient(create_app(settings), headers=HEADERS) as client:
        login(client)
        with client.app.state.sessionmaker() as db:
            db.execute(
                insert(Video),
                [
                    {
                        "id": f"{i:032x}",
                        "title": f"Clip {i}",
                        "status": "ready",
                        "file_path": f"library/{i}.mp4",
                        "meta": {"description": "x" * 500},
                    }
                    for i in range(10000)
                ],
            )
            db.commit()
        report = {"platform": platform.platform(), "size": 10000}
        with client.app.state.engine.connect() as db:
            ddl = db.exec_driver_sql(
                "SELECT sql FROM sqlite_master WHERE name='ix_videos_library_order'"
            ).scalar_one()
        for name in ["without_index", "indexed"]:
            with client.app.state.engine.begin() as db:
                if name == "without_index":
                    db.exec_driver_sql("DROP INDEX IF EXISTS ix_videos_library_order")
                else:
                    db.exec_driver_sql(ddl)
            report[name] = {
                "list": measure(client, "/api/videos"),
                "detail": measure(client, f"/api/videos/{42:032x}"),
            }
        return report


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        print(json.dumps(benchmark(Path(directory)), indent=2))
