"""Retire external playback URLs."""

from importlib import import_module

revision = "0037"
down_revision = "0036"
branch_labels = None
depends_on = None


def upgrade() -> None:
    from alembic import op

    op.drop_table("external_play_tokens")


def downgrade() -> None:
    import_module("reelvault.migrations.versions.0036_external_play_tokens").upgrade()
