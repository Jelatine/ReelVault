"""Cover active videos in the default captured/created order."""

from alembic import op

revision = "0038"
down_revision = "0037"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.execute(
        "CREATE INDEX ix_videos_library_order ON videos "
        "(deleted_at, coalesce(captured_at, created_at) DESC, id, rating)"
    )


def downgrade() -> None:
    op.drop_index("ix_videos_library_order", table_name="videos")
