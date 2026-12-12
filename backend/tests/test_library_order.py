from datetime import UTC, datetime
from pathlib import Path

from alembic import command
from fastapi.testclient import TestClient
from sqlalchemy.orm import Session

from reelvault.db import make_engine
from reelvault.migrate import alembic_config
from reelvault.models import Video


def test_library_order_index_round_trip(tmp_path: Path) -> None:
    engine = make_engine(tmp_path / "library.db")
    cfg = alembic_config(str(engine.url))
    command.upgrade(cfg, "0037")
    with Session(engine) as db:
        db.add(Video(id="old", title="保存", file_path="library/sample.mp4"))
        db.commit()
    query = (
        "SELECT id FROM videos WHERE deleted_at IS NULL AND rating >= 0 "
        "ORDER BY coalesce(captured_at, created_at) DESC, id LIMIT 48"
    )
    for action, version in [
        (command.upgrade, "0038"),
        (command.downgrade, "0037"),
        (command.upgrade, "0038"),
    ]:
        action(cfg, version)
        # Alembic uses its own connection. Reopen to avoid cached EXPLAIN output.
        engine.dispose()
        with engine.connect() as conn:
            plan = " ".join(row[-1] for row in conn.exec_driver_sql("EXPLAIN QUERY PLAN " + query))
            assert ("ix_videos_library_order" in plan) == (version == "0038")
            if version == "0038":
                assert "TEMP B-TREE" not in plan
            assert conn.exec_driver_sql(query).scalar_one() == "old"
            assert conn.exec_driver_sql("PRAGMA integrity_check").scalar_one() == "ok"
    engine.dispose()


def test_library_order_ties_pages_and_filters(client: TestClient) -> None:
    start = datetime(2024, 1, 1, tzinfo=UTC)
    later = datetime(2025, 1, 1, tzinfo=UTC)
    with client.app.state.sessionmaker() as db:
        for name in ["d", "b", "a", "c"]:
            db.add(
                Video(
                    id=name,
                    title=name,
                    file_path=f"library/{name}.mp4",
                    created_at=start,
                    captured_at=later if name == "b" else None,
                    deleted_at=later if name == "d" else None,
                    rating=4 if name == "c" else 0,
                )
            )
        db.commit()

    def ids(**params):
        data = client.get("/api/videos", params={"page_size": 2, **params}).json()
        return [v["id"] for v in data["items"]]

    assert ids() == ["b", "a"]
    assert ids(page=2) == ["c"]
    assert ids(order="asc") == ["a", "c"]
    assert ids(rating_min=3) == ["c"]
    assert ids(trash=True) == ["d"]
