"""Settings → Language model → Local models: the chat tiers "This computer" can serve, downloaded
and uninstalled from the app. A change reaches the router through `models_changed`."""

import asyncio
import logging

from vt_api.domain.llm import resolve_task
from vt_api.domain.local_models import LOCAL_CHAT, LocalChatEntry, local_chat_entry
from vt_api.domain.speech import SpeechSettingsError
from vt_api.ports.speech import ModelFiles
from vt_api.services import downloads
from vt_api.services.engines import EngineSupervisor
from vt_api.services.llm import LlmService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, LLM_TASKS, LlmTask
from vt_contracts.local import LocalChatModel, LocalChatModels

logger = logging.getLogger(__name__)


class LocalModelsService:
    def __init__(self, *, files: ModelFiles, llm: LlmService, supervisor: EngineSupervisor) -> None:
        self._files = files
        self._llm = llm
        self._supervisor = supervisor
        self._download: tuple[LocalChatEntry, asyncio.Task[None]] | None = None
        self._last_error: str | None = None

    async def view(self) -> LocalChatModels:
        present = await self._files.present({entry.model_id for entry in LOCAL_CHAT})
        users = await self._users()
        downloading = self._downloading()
        progress = self._files.progress()
        models = []
        for entry in LOCAL_CHAT:
            done = total = None
            if downloading is entry:
                state = "downloading"
                if progress is not None and progress[0] == entry.model_id:
                    done, total = progress[1].done_bytes, progress[1].total_bytes
            else:
                state = "installed" if entry.model_id in present else "available"
            models.append(
                LocalChatModel(
                    key=entry.key,
                    tier=entry.tier,
                    label=entry.label,
                    alias=entry.alias,
                    approx_mb=entry.approx_mb,
                    state=state,  # type: ignore[arg-type]
                    done_bytes=done,
                    total_bytes=total,
                    in_use_by=users.get(entry.alias, []),
                )
            )
        return LocalChatModels(models=models, last_error=self._last_error)

    async def download(self, key: str) -> LocalChatModels:
        """Starts the download in the background. Raises `SpeechSettingsError`: 404 for an
        unknown model, 409 while any download runs. A failure (507 for the disk, 502) shows in
        `last_error`."""
        entry = self._entry(key)
        if self._downloading() is not None or downloads.busy(self._files):
            raise SpeechSettingsError(
                409, "Another model is downloading: wait for it, or cancel it first."
            )
        self._last_error = None
        self._download = (entry, asyncio.create_task(self._run(entry)))
        return await self.view()

    async def cancel(self, key: str) -> None:
        """The learner's Cancel: through the models folder, so the partial file goes."""
        entry = self._entry(key)
        if self._downloading() is entry:
            await self._files.cancel()

    async def uninstall(self, key: str) -> None:
        """Raises `SpeechSettingsError`: 404 for an unknown model, 409 while a task uses it."""
        entry = self._entry(key)
        tasks = (await self._users()).get(entry.alias, [])
        if tasks:
            raise SpeechSettingsError(
                409,
                f"{entry.label} is in use by {', '.join(tasks)}: choose another model for "
                f"{'them' if len(tasks) > 1 else 'it'} first.",
            )
        if self._downloading() is entry:
            raise SpeechSettingsError(409, f"{entry.label} is downloading: cancel it first.")
        await self._files.delete(entry.model_id)
        await asyncio.shield(self._supervisor.models_changed())

    async def aclose(self) -> None:
        if self._download is not None and not self._download[1].done():
            self._download[1].cancel()
            await asyncio.wait({self._download[1]})

    async def _run(self, entry: LocalChatEntry) -> None:
        try:
            await self._files.download(entry.model_id)
        except Exception as error:  # shown in the list, never an unretrieved task error
            self._last_error = getattr(error, "message", None) or str(error)
            logger.warning("Downloading %s failed: %s", entry.model_id, self._last_error)
            return
        await asyncio.shield(self._supervisor.models_changed())

    def _downloading(self) -> LocalChatEntry | None:
        if self._download is None or self._download[1].done():
            return None
        return self._download[0]

    async def _users(self) -> dict[str, list[LlmTask]]:
        """The tasks that run on "This computer", by model alias."""
        config = await self._llm.config()
        users: dict[str, list[LlmTask]] = {}
        for task in LLM_TASKS:
            resolved = resolve_task(config, task)
            if resolved.provider_id == ENVIRONMENT_PROVIDER_ID:
                users.setdefault(resolved.config.model, []).append(task)
        return users

    @staticmethod
    def _entry(key: str) -> LocalChatEntry:
        entry = local_chat_entry(key)
        if entry is None:
            raise SpeechSettingsError(404, f"There is no local chat model {key!r}.")
        return entry
