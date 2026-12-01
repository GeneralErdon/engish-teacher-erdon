"""Registered chat model providers and the task assignments, saved from the UI in the encrypted
database. Each API key is also sealed in its own column (`SecretBox`), bound to its provider's id
and URL. The environment's provider (`VT_LLM_*`) is never stored: tasks may point at it."""

import logging
from typing import TypeIs

import anyio
from pydantic import SecretStr
from sqlalchemy import delete, select
from sqlalchemy.orm import Session

from vt_api.adapters.secret_box import SecretBoxError
from vt_api.adapters.sql.database import Database
from vt_api.adapters.sql.tables import LlmProviderRow, LlmTaskRow
from vt_api.domain.llm import PROVIDERS, RegisteredProvider, SavedLlmSettings, TaskAssignment
from vt_contracts.llm import LLM_TASKS, LlmTask, ProviderKind

logger = logging.getLogger(__name__)


def _is_kind(value: str) -> TypeIs[ProviderKind]:
    return value in PROVIDERS


def _is_task(value: str) -> TypeIs[LlmTask]:
    return value in LLM_TASKS


def key_context(provider_id: str, base_url: str) -> str:
    """What a sealed key is bound to: moved to another provider or URL, it does not open."""
    return f"llm_providers.api_key|{provider_id}|{base_url}"


class SqlLlmConfigRepository:
    def __init__(self, database: Database) -> None:
        self._db = database

    async def load(self) -> SavedLlmSettings | None:
        return await anyio.to_thread.run_sync(self._load)

    async def save(self, settings: SavedLlmSettings) -> None:
        await anyio.to_thread.run_sync(self._save, settings)

    async def clear(self) -> None:
        await anyio.to_thread.run_sync(self._clear)

    def _load(self) -> SavedLlmSettings | None:
        """`None` when nothing is saved: the environment's settings apply."""
        with Session(self._db.engine) as session:
            provider_rows = session.scalars(
                select(LlmProviderRow).order_by(LlmProviderRow.position)
            ).all()
            task_rows = session.scalars(select(LlmTaskRow)).all()
        if not provider_rows and not task_rows:
            return None
        providers: list[RegisteredProvider] = []
        for row in provider_rows:
            if _is_kind(row.kind):
                providers.append(
                    RegisteredProvider(row.id, row.name, row.kind, row.base_url, self._api_key(row))
                )
            else:
                logger.warning(
                    "Ignoring the saved provider %r: unknown kind %r", row.name, row.kind
                )
        tasks: dict[LlmTask, TaskAssignment] = {}
        for task_row in task_rows:
            if _is_task(task_row.task):
                tasks[task_row.task] = TaskAssignment(task_row.provider_id, task_row.model)
            else:
                logger.warning("Ignoring the saved settings of unknown task %r", task_row.task)
        return SavedLlmSettings(providers=tuple(providers), tasks=tasks)

    def _api_key(self, row: LlmProviderRow) -> SecretStr:
        if row.api_key is None:
            return SecretStr("")
        try:
            return SecretStr(self._db.secrets.open(row.api_key, key_context(row.id, row.base_url)))
        except SecretBoxError:
            logger.error("The saved API key for %s cannot be decrypted: enter it again", row.name)
            return SecretStr("")

    def _save(self, settings: SavedLlmSettings) -> None:
        with Session(self._db.engine) as session, session.begin():
            session.execute(delete(LlmTaskRow))
            session.execute(delete(LlmProviderRow))
            session.add_all(
                LlmProviderRow(
                    id=provider.id,
                    position=position,
                    name=provider.name,
                    kind=provider.kind,
                    base_url=provider.base_url,
                    api_key=self._seal(provider),
                )
                for position, provider in enumerate(settings.providers)
            )
            session.add_all(
                LlmTaskRow(task=task, provider_id=assignment.provider_id, model=assignment.model)
                for task, assignment in settings.tasks.items()
            )

    def _seal(self, provider: RegisteredProvider) -> bytes | None:
        key = provider.api_key.get_secret_value()
        if not key:
            return None
        return self._db.secrets.seal(key, key_context(provider.id, provider.base_url))

    def _clear(self) -> None:
        with Session(self._db.engine) as session, session.begin():
            session.execute(delete(LlmTaskRow))
            session.execute(delete(LlmProviderRow))
