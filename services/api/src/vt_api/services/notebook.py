"""The learning folder: its settings, the note a conversation leaves when it ends, the tutor's
memory, the learner's material requests and the status Settings shows. The note-taking itself
(models, files beyond the note) is the worker's; this service hands it the jobs."""

import asyncio
import contextlib
import logging
from collections.abc import Callable
from datetime import datetime
from pathlib import Path, PurePosixPath
from typing import Final, Protocol
from uuid import uuid4

from vt_api.domain.notebook.memory import memory_block
from vt_api.domain.notebook.mistakes import key_counts
from vt_api.domain.notebook.paths import PROGRESS_FILE, SESSIONS_DIR, STATE_FILE, session_path
from vt_api.domain.notebook.progress import BrokenProgressError, ProgressData, read_progress
from vt_api.domain.notebook.session import (
    SessionMeta,
    SessionRecord,
    render_session_note,
)
from vt_api.domain.notebook.state import (
    NotebookState,
    QueuedRequest,
    StateError,
    dump_state,
    parse_state,
)
from vt_api.ports.notebook import (
    FolderBrowser,
    FolderNotListableError,
    FolderStore,
    FolderStoreFactory,
    FolderUnavailableError,
    NotebookSettingsRepository,
    PathOutsideFolderError,
)
from vt_api.services.folder_cache import FolderCache
from vt_api.services.provider_gate import ProviderGate
from vt_contracts.library import FolderListing
from vt_contracts.notebook import FailedRequestView, NotebookSettings, NotebookView

logger = logging.getLogger(__name__)

RECOVERY_WAIT_S: Final = 1.0
"""How long the api's start waits for pending notes to be queued; past it they are queued in
the background (a sleeping network share)."""

_NAME_ATTEMPTS = 20
"""Fresh names tried for a note when the one chosen appears in the meantime."""


def _local_now() -> datetime:
    return datetime.now().astimezone()


def _absolute_folder(folder: str) -> Path:
    """`~` is the api user's home; anything still relative is refused. (`Path` drops a trailing
    separator.)"""
    try:
        path = Path(folder).expanduser()
    except RuntimeError as error:  # `~someone` with no such user
        raise InvalidFolderError(sentence(f"The folder cannot be used: {error}")) from None
    if not path.is_absolute():
        raise InvalidFolderError("The folder must be an absolute path.")
    return path


def _browsable(path: str) -> Path:
    """A folder to list: `~` expanded, a relative one taken from the api's working folder."""
    try:
        return Path(path).expanduser().absolute()
    except RuntimeError as error:  # `~someone` with no such user
        raise FolderNotListableError(Path(path), str(error)) from None


class InvalidFolderError(ValueError):
    """The folder cannot be used: not absolute, or not creatable and writable. → 422"""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


class UnknownRequestError(LookupError):
    """No failed request has this id. → 404"""

    def __init__(self, request_id: str) -> None:
        self.message = f"No failed request with id {request_id}."
        super().__init__(self.message)


class NoteTaker(Protocol):
    """What the service needs from the note-taking worker."""

    @property
    def last_error(self) -> str | None: ...

    @property
    def state_rebuilt(self) -> bool: ...

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None: ...

    def enqueue_requests(self, root: Path) -> None: ...

    async def recover(self, root: Path) -> None: ...

    async def run(self) -> None: ...


async def session_metas(store: FolderStore, cache: FolderCache) -> list[SessionMeta]:
    """Every readable session note in the folder, through the shared read cache."""
    return await cache.session_metas(store)


def _cannot_read(folder: Path, reason: str) -> str:
    return f"The learning folder {folder} cannot be read ({reason.rstrip('. ')})."


def sentence(text: str) -> str:
    """`text` ending in exactly one full stop, however the reason it quotes ended."""
    return text.rstrip(". ") + "."


async def read_state(store: FolderStore) -> tuple[NotebookState, bool]:
    """`state.json` and whether it was broken (then a fresh state, to rebuild and report)."""
    read = await store.read(STATE_FILE)
    if read is None:
        return NotebookState(), False
    try:
        return parse_state(read.text), False
    except StateError:
        return NotebookState(), True


async def load_state(store: FolderStore) -> NotebookState:
    """`state.json`, or a fresh state when it is missing or broken."""
    return (await read_state(store))[0]


class NotebookService:
    def __init__(
        self,
        *,
        repository: NotebookSettingsRepository,
        folders: FolderStoreFactory,
        default_folder: Path,
        worker: NoteTaker,
        gate: ProviderGate,
        now: Callable[[], datetime] = _local_now,
        new_id: Callable[[], str] = lambda: uuid4().hex,
        state_lock: asyncio.Lock | None = None,
        cache: FolderCache | None = None,
        browser: FolderBrowser | None = None,
    ) -> None:
        self._repository = repository
        self._browser = browser
        self.cache = cache or FolderCache()
        """The read cache every reader of the folder shares."""
        self._folders = folders
        self._default = default_folder
        self._worker = worker
        self._gate = gate
        self._now = now
        self._new_id = new_id
        self._error: str | None = None
        """The latest note that could not be saved where it belongs."""
        self._start_error: str | None = None
        self._rebuilt = False
        self._running: asyncio.Task[None] | None = None
        self._recovering: asyncio.Task[None] | None = None
        self._saving = asyncio.Lock()
        """Conversations closing together (shutdown, two windows) pick names one at a time."""
        self.state_lock = state_lock or asyncio.Lock()
        """Held by whoever changes `state.json` (this service and the worker), so neither
        overwrites the other's change."""

    # ------------------------------------------------------------ settings

    async def _saved_folder(self) -> Path | None:
        settings = await self._repository.load()
        return Path(settings.folder) if settings and settings.folder else None

    async def _folder(self) -> Path:
        return await self._saved_folder() or self._default

    async def store(self) -> FolderStore:
        """The folder in use: the saved one, else `VT_NOTES_DIR`."""
        return self._folders(await self._folder())

    async def auto_material(self) -> bool:
        settings = await self._repository.load()
        return bool(settings and settings.auto_material)

    async def save(self, settings: NotebookSettings) -> NotebookView:
        folder: str | None = None
        if settings.folder is not None:
            path = _absolute_folder(settings.folder)
            try:
                await self._folders(path).ensure()
            except FolderUnavailableError as error:
                raise InvalidFolderError(error.message) from None
            folder = str(path)
        await self._repository.save(
            NotebookSettings(folder=folder, auto_material=settings.auto_material)
        )
        return await self.view()

    async def view(self) -> NotebookView:
        saved = await self._saved_folder()
        folder = saved or self._default
        store = self._folders(folder)
        pending_notes = 0
        state = NotebookState()
        unreadable: str | None = None
        try:
            pending_notes = sum(
                meta.notes == "pending" for meta in await session_metas(store, self.cache)
            )
            state = await load_state(store)
        except FolderUnavailableError as error:
            unreadable = _cannot_read(folder, error.reason)
        except PathOutsideFolderError as error:
            unreadable = _cannot_read(folder, str(error))
        return NotebookView(
            folder=str(folder),
            folder_source="saved" if saved else "environment",
            auto_material=await self.auto_material(),
            pending_notes=pending_notes,
            pending_requests=len(state.requests),
            failed_requests=[
                FailedRequestView(id=failed.id, text=failed.text, error=failed.error)
                for failed in state.failed
            ],
            last_error=self._error or unreadable or self._start_error or self._worker.last_error,
            state_rebuilt=self._rebuilt or self._worker.state_rebuilt,
        )

    async def folders(self, path: str | None) -> FolderListing:
        """Folders on the machine that runs the api, for choosing the learning folder: inside
        `path`, or else the folder in use, or else the api user's home."""
        if self._browser is None:
            msg = "Browsing folders is not available."
            raise FolderNotListableError(Path(path or "."), msg)
        if path is not None:
            listed = await self._browser.listing(_browsable(path))
        else:
            try:
                listed = await self._browser.listing((await self._folder()).absolute())
            except FolderNotListableError:
                listed = await self._browser.listing(Path.home())
        where, parent, names = listed
        return FolderListing(
            path=str(where), parent=str(parent) if parent is not None else None, folders=names
        )

    # ------------------------------------------------------------ conversations

    def conversation_opened(self, provider_id: str) -> None:
        self._gate.opened(provider_id)

    def conversation_closed(self, provider_id: str) -> None:
        self._gate.closed(provider_id)

    async def memory(self) -> str:
        """What the tutor should know at the start of a conversation; `""` on any problem."""
        try:
            store = await self.store()
            progress: ProgressData | None
            read = await store.read(PROGRESS_FILE)
            try:
                progress = read_progress(read.text) if read is not None else None
            except BrokenProgressError:
                progress = None
            metas = await session_metas(store, self.cache)
        except Exception as error:  # never stop a conversation from starting
            logger.warning("The tutor starts without the learning folder's memory: %s", error)
            return ""
        done = [meta for meta in metas if meta.notes == "done" and meta.summary]
        last = max(done, key=lambda meta: meta.started).summary if done else None
        return memory_block(progress, key_counts(metas), last)

    async def save_session(self, record: SessionRecord) -> None:
        """Write the conversation's note and queue its Notes pass. Never raises: a note that
        cannot be written anywhere is logged and reported in the status."""
        if not record.turns:
            return
        try:
            async with self._saving:
                await self._save_session(record)
        except Exception as error:  # the conversation is over; nothing may surface there
            logger.exception("A conversation could not be saved")
            self._error = sentence(f"A conversation could not be saved: {error}")

    async def _save_session(self, record: SessionRecord) -> None:
        text = render_session_note(record, self._now())
        try:
            saved = await self._saved_folder()
        except Exception as error:  # the settings database: the note still has a home
            logger.warning("The saved learning folder could not be read: %s", error)
            path = await self._write_note(self._folders(self._default), record, text)
            self._error = (
                f"The saved settings could not be read ({str(error).rstrip('. ')}); "
                f"the note was saved in {self._default}."
            )
            self._worker.enqueue_notes(self._default, path)
            return
        folder = saved or self._default
        try:
            path = await self._write_note(self._folders(folder), record, text)
            self._error = None
        except FolderUnavailableError as error:
            if saved is None or saved == self._default:
                logger.warning("A conversation could not be saved in %s: %s", folder, error)
                self._error = sentence(f"A conversation could not be saved: {error.reason}")
                return
            try:
                path = await self._write_note(self._folders(self._default), record, text)
            except FolderUnavailableError as fallback_error:
                logger.warning(
                    "A conversation could not be saved in %s nor %s: %s",
                    saved,
                    self._default,
                    fallback_error,
                )
                self._error = sentence(
                    f"A conversation could not be saved: {fallback_error.reason}"
                )
                return
            logger.warning("%s could not be written (%s); saved in %s", saved, error, self._default)
            self._error = (
                f"The learning folder {saved} could not be written "
                f"({error.reason.rstrip('. ')}); the note was saved in {self._default} instead."
            )
            folder = self._default
        self._worker.enqueue_notes(folder, path)

    @staticmethod
    async def _write_note(store: FolderStore, record: SessionRecord, text: str) -> PurePosixPath:
        try:
            taken = {str(path) for path in await store.list(SESSIONS_DIR)}
            for _ in range(_NAME_ATTEMPTS):
                path = session_path(record.started, taken)
                if await store.write_if_unchanged(path, text, None):
                    return path
                taken.add(str(path))  # someone wrote that name in the meantime: never overwrite
        except PathOutsideFolderError as error:
            # `sessions/` leads out of the folder: as unwritable as a missing drive.
            raise FolderUnavailableError(str(error), reason=str(error)) from None
        msg = "No free name for the note"
        raise FolderUnavailableError(msg, reason=msg)

    # ------------------------------------------------------------ material requests

    async def request_material(self, text: str) -> NotebookView:
        store = await self.store()
        async with self.state_lock:
            state, broken = await read_state(store)
            if broken:
                logger.warning("%s was broken: rebuilt to queue a request", STATE_FILE)
                self._rebuilt = True
            request = QueuedRequest(id=self._new_id(), text=text, source="api")
            state = state.model_copy(update={"requests": [*state.requests, request]})
            await store.write(STATE_FILE, dump_state(state))
        self._worker.enqueue_requests(store.root)
        return await self.view()

    async def dismiss(self, request_id: str) -> NotebookView:
        store = await self.store()
        async with self.state_lock:
            state = await load_state(store)
            kept = [failed for failed in state.failed if failed.id != request_id]
            if len(kept) == len(state.failed):
                raise UnknownRequestError(request_id)
            await store.write(STATE_FILE, dump_state(state.model_copy(update={"failed": kept})))
        return await self.view()

    # ------------------------------------------------------------ lifecycle

    async def start(self) -> None:
        """Queue what an earlier run left pending, then let the worker run."""
        if self._running is not None and not self._running.done():
            return
        # Recovery runs beside the worker, not before the api is up: a folder that hangs (a
        # sleeping network share) must not hold up the api's start. It only queues jobs.
        self._recovering = asyncio.create_task(self._recover())
        self._running = asyncio.create_task(self._worker.run())
        await asyncio.wait([self._recovering], timeout=RECOVERY_WAIT_S)  # usually at once

    async def _recover(self) -> None:
        try:
            await self._worker.recover(await self._folder())
        except Exception as error:  # the api still runs: Settings is where to fix the folder
            logger.warning("Pending notes could not be queued at start: %s", error)
            self._start_error = sentence(f"Pending notes could not be queued at start: {error}")

    async def aclose(self) -> None:
        if self._recovering is not None:
            self._recovering.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await self._recovering
            self._recovering = None
        if self._running is None:
            return
        self._running.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await self._running
        self._running = None
