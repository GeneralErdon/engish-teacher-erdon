"""The note-taker reads the session notes through the read cache it is given (library Task 2;
spec: "API" → "The read cache": one cache, shared by every reader, "the note-taker's listings"
among them).

At a start, and in every Notes pass (the mistake counts, the other pending notes to queue), the
worker reads every session note's front matter. Through the cache the api shares, a note the
Settings status or the library has just read is not read again, and the worker's own reads warm
the cache for them. The worker runs over a real folder in a temp dir, through a store that
counts its reads and a cache that records who asked it; its model is down, so a Notes pass gets
as far as reading the notes, then stops.
"""

import asyncio
from collections import Counter
from collections.abc import AsyncIterator, Sequence
from datetime import datetime, timedelta, timezone
from pathlib import Path, PurePosixPath

import pytest
from pydantic import SecretStr

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.llm import (
    ChatMessage,
    ProviderConfig,
    ProviderError,
    SavedLlmSettings,
    environment_config,
)
from vt_api.domain.notebook.frontmatter import join_front_matter, split_front_matter
from vt_api.domain.notebook.paths import session_path
from vt_api.domain.notebook.session import SessionMeta, SessionRecord, render_session_note
from vt_api.ports.llm import ChatModel
from vt_api.ports.notebook import FileText, FolderStore
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_contracts.learner import LearnerProfile

BUENOS_AIRES = timezone(timedelta(hours=-3))
NOW = datetime(2026, 12, 1, 16, 0, tzinfo=BUENOS_AIRES)
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)
EARLIER = datetime(2026, 11, 30, 10, 0, tzinfo=BUENOS_AIRES)
NOTE = session_path(STARTED, set())
DONE = session_path(EARLIER, set())
OWN = PurePosixPath("sessions/my-own-list.md")
"""The learner's own file in `sessions/`: no session note, read all the same."""
DOWN = "The provider is down."
TIMEOUT_S = 10.0
"""Long enough never to fire on a working worker; a broken one fails instead of hanging."""

ENVIRONMENT = environment_config(
    kind="ollama",
    base_url="http://localhost:11434",
    model="gemma-3-4b-it-q4",
    api_key=SecretStr(""),
)


class CountingStore(LocalFolderStore):
    """The local folder, counting the reads of each file."""

    def __init__(self, root: Path) -> None:
        super().__init__(root)
        self.reads: Counter[PurePosixPath] = Counter()

    async def read(self, path: PurePosixPath) -> FileText | None:
        self.reads[path] += 1
        return await super().read(path)


class SpyCache(FolderCache):
    """The real cache, recording the folder of every `session_metas` asked of it."""

    def __init__(self) -> None:
        super().__init__()
        self.asked: list[Path] = []

    async def session_metas(self, store: FolderStore) -> list[SessionMeta]:
        self.asked.append(store.root)
        return await super().session_metas(store)


class Down:
    """A chat model whose provider does not answer."""

    async def stream(
        self, messages: Sequence[ChatMessage], *, max_tokens: int | None = None
    ) -> AsyncIterator[str]:
        await asyncio.sleep(0)
        error: ProviderError | None = ProviderError("unavailable", DOWN)
        if error is not None:
            raise error
        yield ""

    async def list_models(self) -> list[str]:
        return []


class NothingSaved:
    """No LLM settings saved: every task runs on the environment's provider."""

    async def load(self) -> SavedLlmSettings | None:
        return None

    async def save(self, settings: SavedLlmSettings) -> None:
        raise AssertionError("the worker never saves the LLM settings")

    async def clear(self) -> None:
        raise AssertionError("the worker never clears the LLM settings")


class NoSavedProfile:
    async def load(self) -> LearnerProfile | None:
        return None

    async def save(self, profile: LearnerProfile) -> None:
        raise AssertionError("the worker never saves the profile")


def _down(provider: ProviderConfig) -> ChatModel:
    return Down()


async def _no_auto_material() -> bool:
    return False


def _pending_note() -> str:
    record = SessionRecord(started=STARTED, level="B1", conversation_model="Ollama · gemma")
    record.learner("t1", "Yesterday I goed to an interview.", "text")
    record.tutor("t1", "How did it go?", interrupted=False)
    return render_session_note(record, STARTED + timedelta(minutes=20))


def _done_note() -> str:
    meta: dict[str, object] = {
        "type": "session",
        "started": EARLIER.isoformat(),
        "ended": (EARLIER + timedelta(minutes=20)).isoformat(),
        "level": "B1",
        "notes": "done",
        "summary": "Practicó artículos.",
        "mistakes": [{"key": "k", "label": "Articles", "examples": ["I have car"]}],
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** I have car.\n\n")


@pytest.fixture
def root(tmp_path: Path) -> Path:
    folder = tmp_path / "learning"
    for path, text in ((NOTE, _pending_note()), (DONE, _done_note()), (OWN, "Words I like.\n")):
        target = folder / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
    return folder


@pytest.fixture
def store(root: Path) -> CountingStore:
    return CountingStore(root)


def _worker(store: FolderStore, cache: FolderCache | None) -> NotebookWorker:
    def folders(folder: Path) -> FolderStore:
        assert folder == store.root
        return store

    return NotebookWorker(
        llm=LlmService(repository=NothingSaved(), chat_models=_down, environment=ENVIRONMENT),
        learner=LearnerService(
            repository=NoSavedProfile(),
            environment=LearnerProfile(level="B1", explanations="native"),
            native_language="es",
        ),
        folders=folders,
        gate=ProviderGate(),
        auto_material=_no_auto_material,
        now=lambda: NOW,
        new_id=lambda: "id-1",
        cache=cache,
    )


def _session_reads(store: CountingStore) -> dict[PurePosixPath, int]:
    return {path: count for path, count in store.reads.items() if path.parent == NOTE.parent}


async def test_recovery_reads_the_session_notes_through_the_cache_given(
    root: Path, store: CountingStore
) -> None:
    """The Settings status (say) has just read the session notes into the shared cache: taking
    up what an earlier run left reads none of them again, and still finds the pending note."""
    cache = SpyCache()
    warmed = await cache.session_metas(store)
    worker = _worker(store, cache)

    await worker.recover(root)

    assert sorted(meta.path for meta in warmed) == [DONE, NOTE]
    assert cache.asked == [root, root]
    assert _session_reads(store) == {DONE: 1, NOTE: 1, OWN: 1}
    running = asyncio.create_task(worker.run())
    try:
        async with asyncio.timeout(TIMEOUT_S):
            await worker.drain()  # the pending note was queued: its pass ran, and failed
    finally:
        running.cancel()
        await asyncio.gather(running, return_exceptions=True)
    assert worker.last_error is not None
    assert DOWN in worker.last_error
    assert split_front_matter((root / NOTE).read_text(encoding="utf-8"))[0]["notes_error"] == DOWN


async def test_a_notes_pass_reads_the_session_notes_through_the_same_cache(
    root: Path, store: CountingStore
) -> None:
    """Every look the worker takes at the session notes goes to the one cache it was given,
    across jobs: after recovery, a Notes pass (which counts the mistakes of every session) reads
    the other notes no more. Only the note being passed is read by itself, as before."""
    cache = SpyCache()
    worker = _worker(store, cache)
    running = asyncio.create_task(worker.run())
    try:
        await worker.recover(root)
        async with asyncio.timeout(TIMEOUT_S):
            await worker.drain()
    finally:
        running.cancel()
        await asyncio.gather(running, return_exceptions=True)

    assert worker.last_error is not None
    assert DOWN in worker.last_error  # not vacuous: the pass got as far as asking the model
    assert len(cache.asked) >= 2  # recovery, then the pass's mistake counts
    assert set(cache.asked) == {root}
    assert _session_reads(store)[DONE] == 1
    assert _session_reads(store)[OWN] == 1


async def test_without_a_cache_the_worker_keeps_one_of_its_own(
    root: Path, store: CountingStore
) -> None:
    """No cache given (tests, or an api built without the library): the worker makes one and
    keeps it, so a second recovery reads no session note again."""
    worker = _worker(store, None)

    await worker.recover(root)
    await worker.recover(root)

    assert _session_reads(store) == {DONE: 1, NOTE: 1, OWN: 1}
