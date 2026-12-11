"""Short-lived tokens for opening originals in a local player."""

import sqlalchemy as sa
from alembic import op

revision = "0036"
down_revision = "0035"
branch_labels = None
depends_on = None


def upgrade() -> None:
    op.create_table(
        "external_play_tokens",
        sa.Column("token_hash", sa.String(64), primary_key=True),
        sa.Column(
            "video_id",
            sa.String(32),
            sa.ForeignKey("videos.id", ondelete="CASCADE"),
            nullable=False,
        ),
        sa.Column(
            "user_id",
            sa.Integer(),
            sa.ForeignKey("users.id", ondelete="CASCADE"),
            nullable=False,
        ),
        sa.Column("created_at", sa.DateTime(), nullable=False),
        sa.Column("expires_at", sa.DateTime(), nullable=False),
    )
    op.create_index("ix_external_play_tokens_video_id", "external_play_tokens", ["video_id"])
    op.create_index("ix_external_play_tokens_user_id", "external_play_tokens", ["user_id"])
    op.create_index("ix_external_play_tokens_expires_at", "external_play_tokens", ["expires_at"])


def downgrade() -> None:
    op.drop_index("ix_external_play_tokens_expires_at", table_name="external_play_tokens")
    op.drop_index("ix_external_play_tokens_user_id", table_name="external_play_tokens")
    op.drop_index("ix_external_play_tokens_video_id", table_name="external_play_tokens")
    op.drop_table("external_play_tokens")
