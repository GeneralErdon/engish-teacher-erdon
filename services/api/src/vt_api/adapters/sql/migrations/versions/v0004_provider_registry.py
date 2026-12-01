"""A registry of providers and a provider and model per AI task.

Before: one row per provider kind, each with its own model, and the active kind in
`llm_settings`. After: providers with an id and a name (any kind more than once), and
`llm_tasks` giving each task a provider id and a model. Each saved provider becomes a registered
one named after its preset; the active one and its model become the conversation's; the
corrections follow the conversation. API keys are sealed again: they were bound to the kind and
URL, now to the provider's id and URL.

Revision ID: 0004
Revises: 0003
Create Date: 2026-11-30
"""

import logging
from datetime import datetime
from uuid import uuid4

import sqlalchemy as sa
from alembic import context, op

# Only the encryption box comes from the app: it is what opens and seals the keys.
from vt_api.adapters.secret_box import SecretBox, SecretBoxError

revision: str = "0004"
down_revision: str | None = "0003"
branch_labels: str | None = None
depends_on: str | None = None

logger = logging.getLogger(__name__)

# The presets as they were named on 2026-11-30, in the settings screen's order. Written here, not
# imported: a migration must do the same thing whatever the app later becomes.
_LABELS = {
    "ollama": "Ollama",
    "ollama_cloud": "Ollama Cloud",
    "openai": "OpenAI",
    "anthropic": "Anthropic",
    "gemini": "Google Gemini",
    "openai_compatible": "OpenAI-compatible",
    "anthropic_compatible": "Anthropic-compatible",
}


def _kind_context(kind: str, base_url: str) -> str:
    return f"llm_providers.api_key|{kind}|{base_url}"


def _id_context(provider_id: str, base_url: str) -> str:
    return f"llm_providers.api_key|{provider_id}|{base_url}"


def _secrets() -> SecretBox:
    box = context.config.attributes.get("secrets")
    if not isinstance(box, SecretBox):
        msg = "migration 0004 seals API keys again: pass the SecretBox as attributes['secrets']"
        raise TypeError(msg)
    return box


def _reseal(box: SecretBox, sealed: bytes | None, old: str, new: str, owner: str) -> bytes | None:
    if sealed is None:
        return None
    try:
        key = box.open(sealed, old)
    except SecretBoxError:
        logger.error("The saved API key for %s cannot be decrypted: enter it again", owner)
        return None
    return box.seal(key, new)


def _updated_at() -> sa.Column[datetime]:
    return sa.Column(
        "updated_at", sa.DateTime(timezone=True), server_default=sa.func.now(), nullable=False
    )


def _order(kind: str) -> int:
    return list(_LABELS).index(kind) if kind in _LABELS else len(_LABELS)


def upgrade() -> None:
    box = _secrets()
    bind = op.get_bind()
    old_rows = bind.execute(
        sa.text("SELECT kind, base_url, model, api_key FROM llm_providers")
    ).all()
    active = bind.execute(sa.text("SELECT active FROM llm_settings WHERE id = 1")).scalar()

    op.drop_table("llm_providers")
    op.drop_table("llm_settings")
    providers = op.create_table(
        "llm_providers",
        sa.Column("id", sa.String(length=40), nullable=False),
        sa.Column("position", sa.Integer(), nullable=False),
        sa.Column("name", sa.String(length=60), nullable=False),
        sa.Column("kind", sa.String(length=40), nullable=False),
        sa.Column("base_url", sa.String(length=2048), nullable=False),
        sa.Column("api_key", sa.LargeBinary(), nullable=True),
        _updated_at(),
        sa.PrimaryKeyConstraint("id", name=op.f("pk_llm_providers")),
    )
    tasks = op.create_table(
        "llm_tasks",
        sa.Column("task", sa.String(length=20), nullable=False),
        sa.Column("provider_id", sa.String(length=40), nullable=False),
        sa.Column("model", sa.String(length=200), nullable=False),
        _updated_at(),
        sa.PrimaryKeyConstraint("task", name=op.f("pk_llm_tasks")),
    )

    new_rows = []
    conversation = None
    for position, (kind, base_url, model, sealed) in enumerate(
        sorted(old_rows, key=lambda row: _order(row.kind))
    ):
        provider_id = uuid4().hex
        new_rows.append(
            {
                "id": provider_id,
                "position": position,
                "name": _LABELS.get(kind, kind),
                "kind": kind,
                "base_url": base_url,
                "api_key": _reseal(
                    box,
                    sealed,
                    _kind_context(kind, base_url),
                    _id_context(provider_id, base_url),
                    kind,
                ),
            }
        )
        if kind == active:
            conversation = {"task": "conversation", "provider_id": provider_id, "model": model}
    if new_rows:
        op.bulk_insert(providers, new_rows)
    if conversation is not None:
        op.bulk_insert(tasks, [conversation])


def downgrade() -> None:
    """Lossy: one provider per kind (the conversation's, else the first), and the
    conversation's provider active. Nothing is active when the conversation used the
    environment's provider: the environment applies again."""
    box = _secrets()
    bind = op.get_bind()
    rows = bind.execute(
        sa.text("SELECT id, kind, base_url, api_key FROM llm_providers ORDER BY position")
    ).all()
    conversation = bind.execute(
        sa.text("SELECT provider_id, model FROM llm_tasks WHERE task = 'conversation'")
    ).first()

    kept: dict[str, tuple[str, str, bytes | None]] = {}
    for provider_id, kind, base_url, sealed in rows:
        is_conversation = conversation is not None and conversation.provider_id == provider_id
        if kind not in kept or is_conversation:
            kept[kind] = (provider_id, base_url, sealed)

    op.drop_table("llm_tasks")
    op.drop_table("llm_providers")
    settings = op.create_table(
        "llm_settings",
        sa.Column("id", sa.Integer(), nullable=False),
        sa.Column("active", sa.String(length=40), nullable=False),
        _updated_at(),
        sa.CheckConstraint("id = 1", name=op.f("ck_llm_settings_single_row")),
        sa.PrimaryKeyConstraint("id", name=op.f("pk_llm_settings")),
    )
    providers = op.create_table(
        "llm_providers",
        sa.Column("kind", sa.String(length=40), nullable=False),
        sa.Column("base_url", sa.String(length=2048), nullable=False),
        sa.Column("model", sa.String(length=200), nullable=False),
        sa.Column("api_key", sa.LargeBinary(), nullable=True),
        _updated_at(),
        sa.PrimaryKeyConstraint("kind", name=op.f("pk_llm_providers")),
    )

    active = None
    old_rows = []
    for kind, (provider_id, base_url, sealed) in kept.items():
        is_conversation = conversation is not None and conversation.provider_id == provider_id
        if is_conversation:
            active = kind
        old_rows.append(
            {
                "kind": kind,
                "base_url": base_url,
                "model": conversation.model if conversation is not None and is_conversation else "",
                "api_key": _reseal(
                    box,
                    sealed,
                    _id_context(provider_id, base_url),
                    _kind_context(kind, base_url),
                    kind,
                ),
            }
        )
    if old_rows:
        op.bulk_insert(providers, old_rows)
    if active is not None:
        op.bulk_insert(settings, [{"id": 1, "active": active}])
