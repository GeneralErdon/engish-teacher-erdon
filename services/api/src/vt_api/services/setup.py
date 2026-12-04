"""The first run of the all-in-one app (spec: "Setup state", "Downloads", "The first-run screen").

The state is derived from the models folder and the settings, never stored:
- **voice ready:** the selected whisper.cpp file and Kokoro are in the models folder;
- **chat ready:** the conversation resolves to "This computer" and its model's file is there, or
  to a saved provider (its Test passed in the UI; nothing about it is stored here).

`start` queues what is missing, one model at a time: the recognition model, Kokoro, then the
chat tier ("On this computer"). The engines are told after each download. A failed download
stops the queue with its error and keeps its partial file, so "Try again" continues it. Only the
learner's `cancel` removes a partial file; closing the app keeps it for the next launch.
"""

import asyncio
import logging
from dataclasses import dataclass, field

from vt_api.domain.llm import resolve_task
from vt_api.domain.local_models import LOCAL_CHAT, LocalChatEntry
from vt_api.domain.speech import LOCAL_VOICE, SpeechSettingsError, entry_for
from vt_api.ports.speech import ModelFiles
from vt_api.services import downloads
from vt_api.services.engines import EngineSupervisor
from vt_api.services.llm import LlmService
from vt_api.services.speech import SpeechService
from vt_api.services.system import SystemService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, TaskInput
from vt_contracts.local import SetupChoice, SetupItem, SetupState

logger = logging.getLogger(__name__)

_OWNER = "the first-run queue"
_SPARE = 1.1
"""Room to spare on the disk beyond the models' size, as each download asks too."""


class SetupBusy(SpeechSettingsError):  # noqa: N818 (a condition: the queue or a download runs)
    def __init__(self, message: str) -> None:
        super().__init__(409, message)


@dataclass
class _Item:
    key: str
    model_id: str
    label: str
    approx_mb: int
    state: str = "waiting"
    error: str | None = None


@dataclass
class _Queue:
    items: list[_Item]
    tier: LocalChatEntry | None
    task: asyncio.Task[None] | None = field(default=None)
    """None until the queue's answer is ready: it starts once `start` has read its state."""

    def done(self) -> bool:
        return self.task is not None and self.task.done()


class SetupService:
    def __init__(
        self,
        *,
        files: ModelFiles,
        llm: LlmService,
        speech: SpeechService,
        supervisor: EngineSupervisor,
        system: SystemService,
    ) -> None:
        self._files = files
        self._llm = llm
        self._speech = speech
        self._supervisor = supervisor
        self._system = system
        self._queue: _Queue | None = None
        self._engines: asyncio.Task[None] | None = None
        """The engines' restart after a download: it finishes even when the queue is cancelled."""

    async def state(self) -> SetupState:
        recognition = await self._recognition_model()
        present = await self._files.present({recognition, LOCAL_VOICE.model_id})
        voice_ready = {recognition, LOCAL_VOICE.model_id} <= present
        chat_ready = await self._chat_ready()
        queue = self._queue
        if queue is not None:
            items = [self._view(item) for item in queue.items]
        else:
            items = [
                SetupItem(key=i.key, label=i.label, approx_mb=i.approx_mb, state="needed")
                for i in self._voice_items(recognition)
                if i.model_id not in present
            ]
        return SetupState(
            voice_ready=voice_ready,
            chat_ready=chat_ready,
            ready=voice_ready and chat_ready,
            running=self._running(),
            items=items,
        )

    async def start(self, choice: SetupChoice) -> SetupState:
        """Raises `SetupBusy` (409) while the queue or any download runs, and
        `SpeechSettingsError`: 422 without a tier for a local choice, 507 before any download
        when the missing models do not fit on the disk."""
        if choice.chat == "local" and choice.tier is None:
            raise SpeechSettingsError(422, "Choose the size of the local chat model.")
        if self._running():
            raise SetupBusy("The first-run downloads are running already.")
        if downloads.busy(self._files):
            raise SetupBusy("Another model is downloading: wait for it, or cancel it first.")
        tier = next((e for e in LOCAL_CHAT if e.tier == choice.tier), None)
        wanted = self._voice_items(await self._recognition_model())
        if choice.chat == "local" and tier is not None:
            wanted.append(_Item(tier.key, tier.model_id, tier.label, tier.approx_mb))
        present = await self._files.present({item.model_id for item in wanted})
        missing = [item for item in wanted if item.model_id not in present]
        await self._check_space(missing)
        if self._running() or self._files.progress() is not None:  # one started meanwhile
            raise SetupBusy("Another model is downloading: wait for it, or cancel it first.")
        queue = _Queue(missing, tier if choice.chat == "local" else None)
        self._queue = queue
        downloads.reserve(self._files, _OWNER)  # until the queue ends
        started = await self.state()  # before the first download can end
        queue.task = asyncio.create_task(self._run(queue))
        return started

    async def cancel(self) -> SetupState:
        """The learner's Cancel: the running download stops and its partial file goes."""
        queue = self._queue
        if queue is not None and queue.task is not None and not queue.task.done():
            if any(item.state == "downloading" for item in queue.items):
                await self._files.cancel()
            queue.task.cancel()
            await asyncio.wait({queue.task})
        await self._engines_settled()
        return await self.state()

    async def aclose(self) -> None:
        """Closing the app: the download stops and keeps its partial file for the next launch."""
        queue = self._queue
        if queue is not None and queue.task is not None and not queue.task.done():
            queue.task.cancel()
            await asyncio.wait({queue.task})
        await self._engines_settled()

    # ------------------------------------------------------------------ the queue

    async def _run(self, queue: _Queue) -> None:
        try:
            await self._download_all(queue)
        finally:
            downloads.release(self._files, _OWNER)

    async def _download_all(self, queue: _Queue) -> None:
        try:
            for item in queue.items:
                item.state = "downloading"
                try:
                    await self._files.download(item.model_id)
                except Exception as error:  # every failure ends the queue on a message
                    item.state = "failed"
                    item.error = getattr(error, "message", None) or str(error) or repr(error)
                    logger.warning("First-run download of %s failed: %s", item.model_id, error)
                    _not_waiting(queue)
                    return
                item.state = "done"
                await self._models_changed()
            if queue.tier is not None:
                await self._llm.assign_task(
                    "conversation",
                    TaskInput(provider_id=ENVIRONMENT_PROVIDER_ID, model=queue.tier.alias),
                )
        except asyncio.CancelledError:
            _not_waiting(queue)
            raise

    async def _models_changed(self) -> None:
        """Shielded: a cancel must not leave the router stopped halfway through a restart."""
        self._engines = asyncio.ensure_future(self._supervisor.models_changed())
        await asyncio.shield(self._engines)

    async def _engines_settled(self) -> None:
        engines = self._engines
        if engines is not None and not engines.done():
            await asyncio.wait({engines})

    def _running(self) -> bool:
        return self._queue is not None and not self._queue.done()

    # ------------------------------------------------------------------ the state

    async def _recognition_model(self) -> str:
        return (await self._speech.view()).stt_gpu_model

    async def _chat_ready(self) -> bool:
        resolved = resolve_task(await self._llm.config(), "conversation")
        if resolved.provider_id != ENVIRONMENT_PROVIDER_ID:
            return True
        tier = next((e for e in LOCAL_CHAT if e.alias == resolved.config.model), None)
        return tier is not None and bool(await self._files.present({tier.model_id}))

    def _voice_items(self, recognition: str) -> list[_Item]:
        entry = entry_for(recognition)
        return [
            _Item(
                entry.key if entry else recognition,
                recognition,
                entry.label if entry else recognition,
                entry.approx_mb if entry else 0,
            ),
            _Item(LOCAL_VOICE.key, LOCAL_VOICE.model_id, LOCAL_VOICE.label, LOCAL_VOICE.approx_mb),
        ]

    def _view(self, item: _Item) -> SetupItem:
        progress = self._files.progress()
        done, total = 0, None
        if item.state == "downloading" and progress is not None and progress[0] == item.model_id:
            done, total = progress[1].done_bytes, progress[1].total_bytes
        return SetupItem(
            key=item.key,
            label=item.label,
            approx_mb=item.approx_mb,
            state=item.state,  # type: ignore[arg-type]
            done_bytes=done,
            total_bytes=total,
            error=item.error,
        )

    async def _check_space(self, missing: list[_Item]) -> None:
        # A model with a kept partial (a disk that filled up, Try again) checks its own missing
        # bytes when its download starts: asking here for its whole size would refuse a resume.
        partial = await self._files.incomplete()
        counted = [item for item in missing if item.model_id not in partial]
        needed = round(sum(item.approx_mb for item in counted) * _SPARE)
        if not counted:
            return
        free = await asyncio.to_thread(self._system.disk_free_mb)
        if free < needed:
            raise SpeechSettingsError(
                507,
                f"Not enough disk space: the models need about {needed} MB and {free} MB are free.",
            )


def _not_waiting(queue: _Queue) -> None:
    """The queue stopped: nothing waits for it any more."""
    for item in queue.items:
        if item.state in ("waiting", "downloading"):
            item.state = "needed"
