"""The learning folder's settings: the folder (none: `VT_NOTES_DIR`) and the Automatic material
switch, off by default.

Revision ID: 0005
Revises: 0004
Create Date: 2026-12-01
"""

import sqlalchemy as sa
from alembic import op

revision: str = "0005"
down_revision: str | None = "0004"
branch_labels: str | None = None
depends_on: str | None = None


def upgrade() -> None:
    op.create_table(
        "notebook_settings",
        sa.Column("id", sa.Integer(), nullable=False),
        sa.Column("folder", sa.String(length=1024), nullable=True),
        sa.Column("auto_material", sa.Boolean(), server_default=sa.false(), nullable=False),
        sa.Column(
            "updated_at", sa.DateTime(timezone=True), server_default=sa.func.now(), nullable=False
        ),
        sa.CheckConstraint("id = 1", name=op.f("ck_notebook_settings_single_row")),
        sa.PrimaryKeyConstraint("id", name=op.f("pk_notebook_settings")),
    )


def downgrade() -> None:
    op.drop_table("notebook_settings")
