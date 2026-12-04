"""The learner profile saved from the UI, in the encrypted database."""

import logging

import anyio
from pydantic import ValidationError

from vt_api.adapters.sql.database import Database, write_single_row
from vt_api.adapters.sql.tables import LearnerProfileRow
from vt_contracts.learner import LearnerProfile

logger = logging.getLogger(__name__)


class SqlLearnerProfileRepository:
    def __init__(self, database: Database) -> None:
        self._db = database

    async def load(self) -> LearnerProfile | None:
        return await anyio.to_thread.run_sync(self._load)

    async def save(self, profile: LearnerProfile) -> None:
        await anyio.to_thread.run_sync(self._save, profile)

    def _load(self) -> LearnerProfile | None:
        """`None` when nothing usable is saved: the environment's defaults apply."""
        with self._db.session() as session:
            row = session.get(LearnerProfileRow, 1)
        if row is None:
            return None
        try:
            return LearnerProfile.model_validate(
                {"level": row.level, "explanations": row.explanations}
            )
        except ValidationError:
            logger.warning("Ignoring an unreadable saved learner profile")
            return None

    def _save(self, profile: LearnerProfile) -> None:
        with self._db.session() as session, session.begin():
            write_single_row(
                session,
                LearnerProfileRow,
                {"level": profile.level, "explanations": profile.explanations},
            )
