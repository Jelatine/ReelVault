from __future__ import annotations

from datetime import timedelta

from reelvault.auth import hash_token
from reelvault.models import ExternalPlayToken, utcnow

from .conftest import upload_ready


def test_mint_requires_login_and_serves_range(client, samples):
    video = upload_ready(client, samples["a"])
    client.post("/api/auth/logout")
    assert client.post(f"/api/videos/{video['id']}/external-play").status_code == 401

    from .conftest import login

    login(client)
    minted = client.post(f"/api/videos/{video['id']}/external-play")
    assert minted.status_code == 200, minted.text
    body = minted.json()
    assert body["url"].startswith("/api/external-play/")
    assert body["expires_at"]

    original = samples["a"].read_bytes()
    client.post("/api/auth/logout")
    whole = client.get(body["url"])
    assert whole.status_code == 200
    assert whole.content == original
    assert whole.headers["accept-ranges"] == "bytes"

    part = client.get(body["url"], headers={"Range": "bytes=10-19"})
    assert part.status_code == 206
    assert part.content == original[10:20]
    assert part.headers["content-range"] == f"bytes 10-19/{len(original)}"

    head = client.head(body["url"])
    assert head.status_code == 200
    assert int(head.headers["content-length"]) == len(original)


def test_invalid_expired_and_deleted_tokens_are_rejected(client, samples):
    video = upload_ready(client, samples["a"])
    minted = client.post(f"/api/videos/{video['id']}/external-play").json()
    url = minted["url"]
    token = url.rsplit("/", 1)[-1]

    bad = client.get("/api/external-play/not-a-real-token")
    assert bad.status_code == 404
    assert bad.json()["code"] == "external_play_invalid"

    with client.app.state.sessionmaker() as db:
        row = db.get(ExternalPlayToken, hash_token(token))
        assert row is not None
        row.expires_at = utcnow() - timedelta(seconds=1)
        db.commit()
    expired = client.get(url)
    assert expired.status_code == 404
    assert expired.json()["code"] == "external_play_invalid"

    again = client.post(f"/api/videos/{video['id']}/external-play").json()
    assert client.delete(f"/api/videos/{video['id']}").status_code == 200
    deleted = client.get(again["url"])
    assert deleted.status_code == 404
    assert deleted.json()["code"] == "external_play_invalid"
    assert client.post(f"/api/videos/{video['id']}/external-play").status_code == 404
