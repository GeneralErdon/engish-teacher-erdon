"""The learning folder and the Automatic material switch saved from the UI."""

import logging

import anyio
from pydantic import ValidationError

from vt_api.adapters.sql.database import Database, write_single_row
from vt_api.adapters.sql.tables import NotebookSettingsRow
from vt_contracts.notebook import NotebookSettings

logger = logging.getLogger(__name__)


class SqlNotebookSettingsRepository:
    def __init__(self, database: Database) -> None:
        self._db = database

    async def load(self) -> NotebookSettings | None:
        return await anyio.to_thread.run_sync(self._load)

    async def save(self, settings: NotebookSettings) -> None:
        await anyio.to_thread.run_sync(self._save, settings)

    def _load(self) -> NotebookSettings | None:
        """`None` when nothing usable is saved: `VT_NOTES_DIR`, switch off."""
        with self._db.session() as session:
            row = session.get(NotebookSettingsRow, 1)
        if row is None:
            return None
        try:
            return NotebookSettings(folder=row.folder, auto_material=bool(row.auto_material))
        except ValidationError:
            logger.warning("Ignoring unreadable saved notebook settings")
            return None

    def _save(self, settings: NotebookSettings) -> None:
        with self._db.session() as session, session.begin():
            write_single_row(session, NotebookSettingsRow, settings.model_dump())
