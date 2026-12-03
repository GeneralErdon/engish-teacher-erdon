"""The notebook service (spec: "Settings and API", "The pipeline", "What the tutor remembers",
"Status and errors").

The service saves the learning folder setting, writes a conversation's note when it ends (into
`VT_NOTES_DIR` when the saved folder cannot be written), builds the tutor's memory from the
folder, queues the learner's material requests and reports the status. The folder is an
in-memory fake that lists and stamps files as the local adapter does (the tests about races,
symlinks and the system's own words use the real adapter on a temp dir); the worker is a fake
that records what it is handed.
"""

import asyncio
import builtins
import itertools
import logging
import re
import sqlite3
from collections import Counter
from collections.abc import Callable
from datetime import datetime, timedelta, timezone
from pathlib import Path, PurePosixPath

import pytest

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.notebook.frontmatter import join_front_matter, split_front_matter
from vt_api.domain.notebook.memory import MEMORY_MAX_CHARS
from vt_api.domain.notebook.session import SessionRecord, read_session_meta, render_session_note
from vt_api.domain.notebook.state import (
    CreatedFile,
    FailedRequest,
    NotebookState,
    QueuedRequest,
    dump_state,
    parse_state,
)
from vt_api.ports import notebook as ports
from vt_api.ports.notebook import FileText, FolderStoreFactory, FolderUnavailableError, Stamp
from vt_api.services.notebook import (
    InvalidFolderError,
    NotebookService,
    UnknownRequestError,
    session_metas,
)
from vt_api.services.provider_gate import ProviderGate
from vt_contracts.notebook import FailedRequestView, NotebookSettings, NotebookView

BUENOS_AIRES = timezone(timedelta(hours=-3))
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)
NOW = datetime(2026, 12, 1, 15, 52, 40, tzinfo=BUENOS_AIRES)
"""The fixed clock: when every conversation in these tests ends."""
MODEL = "Anthropic · claude-sonnet-4-5"

DEFAULT = Path("/srv/voice-tutor/notes")
"""`VT_NOTES_DIR`: the folder when none is saved, and the fallback when the saved one fails."""
SAVED = Path("/media/usb/learning")
"""A folder the learner saved from Settings."""

TOP = PurePosixPath()
"""The learning folder itself, as the directory to scan."""
FOLDER_STAMP = Stamp(mtime_ns=0, size=0)
"""A folder's stamp in the in-memory folder: the service only ever compares files' stamps."""

NOTE = PurePosixPath("sessions/2026-12-01-1530.md")
NOTE_2 = PurePosixPath("sessions/2026-12-01-1530-2.md")
STATE = PurePosixPath(".tutor/state.json")
PROGRESS = PurePosixPath("progress.md")

RELATIVE = "The folder must be an absolute path."
HEADER = "What you know about this learner from their learning folder:"
INTERVIEW = "Hold a job interview in English"
FOCUS = "Irregular past forms when telling stories."
MISTAKES_LINE = "- Recurring mistakes: Irregular past simple (3 sessions)"


# ---------------------------------------------------------------- fakes


class MemoryFolder:
    """A learning folder in memory. It lists `.md` and `.json` files outside dot-folders and
    stamps every write, as the local adapter does. `unwritable` (or `unreadable`) holds the
    system's reason when writes (or reads too) fail, as for a missing drive or a permission
    change."""

    _clock = itertools.count(1)

    def __init__(self, root: Path) -> None:
        self._root = root
        self.files: dict[PurePosixPath, str] = {}
        self._stamps: dict[PurePosixPath, Stamp] = {}
        self.ensured = 0
        self.guarded: builtins.list[tuple[PurePosixPath, Stamp | None]] = []
        """Every `write_if_unchanged`: the path and the stamp it expected."""
        self.unwritable: str | None = None
        self.unreadable: str | None = None

    @property
    def root(self) -> Path:
        return self._root

    def put(self, path: PurePosixPath, text: str) -> None:
        """A file the learner (or an earlier api run) left in the folder."""
        self.files[path] = text
        self._stamps[path] = Stamp(mtime_ns=next(self._clock), size=len(text.encode()))

    def _fail(self, reason: str | None, doing: str) -> None:
        if reason is not None:
            raise FolderUnavailableError(
                f"The learning folder could not be {doing}: {reason}.", reason=reason
            )

    async def ensure(self) -> None:
        self._fail(self.unreadable or self.unwritable, "used")
        self.ensured += 1

    async def read(self, path: PurePosixPath) -> FileText | None:
        self._fail(self.unreadable, "read")
        if path not in self.files:
            return None
        return FileText(text=self.files[path], stamp=self._stamps[path])

    async def write(self, path: PurePosixPath, text: str) -> None:
        self._fail(self.unreadable or self.unwritable, "written")
        self.put(path, text)

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        self._fail(self.unreadable or self.unwritable, "written")
        self.guarded.append((path, expected))
        if self._stamps.get(path) != expected:
            return False
        self.put(path, text)
        return True

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        self._fail(self.unreadable, "read")
        depth = len(directory.parts)
        found: builtins.list[PurePosixPath] = []
        for path in self.files:
            if path.parts[:depth] != directory.parts or path.suffix not in {".md", ".json"}:
                continue
            inner = path.parts[depth:]
            if any(part.startswith(".") for part in inner):
                continue
            if recursive or len(inner) == 1:
                found.append(path)
        return sorted(found)

    async def scan(
        self, directory: PurePosixPath = TOP, *, recursive: bool = True
    ) -> builtins.list[ports.Entry]:
        """The folders (implied by the files' paths) and the files `list` would give, with
        their stamps, sorted by path."""
        self._fail(self.unreadable, "read")
        depth = len(directory.parts)
        found: dict[PurePosixPath, ports.Entry] = {}
        for path, stamp in self._stamps.items():
            inner = path.parts[depth:]
            if path.parts[:depth] != directory.parts or path.suffix not in {".md", ".json"}:
                continue
            if any(part.startswith(".") for part in inner):
                continue
            if recursive or len(inner) == 1:
                found[path] = ports.Entry(path=path, kind="file", stamp=stamp)
            folders = len(inner) - 1 if recursive else min(len(inner) - 1, 1)
            for level in range(1, folders + 1):
                folder = directory.joinpath(*inner[:level])
                found[folder] = ports.Entry(path=folder, kind="folder", stamp=FOLDER_STAMP)
        return sorted(found.values(), key=lambda entry: entry.path)

    async def make_folder(self, path: PurePosixPath) -> None:
        raise AssertionError("the notebook service never makes folders")

    async def move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        raise AssertionError("the notebook service never moves files")

    async def trash(self, path: PurePosixPath) -> PurePosixPath:
        raise AssertionError("the notebook service never deletes files")


class Folders:
    """The `FolderStoreFactory`: one `MemoryFolder` per root, made on first use."""

    def __init__(self) -> None:
        self.made: dict[Path, MemoryFolder] = {}

    def __call__(self, root: Path) -> MemoryFolder:
        if root not in self.made:
            self.made[root] = MemoryFolder(root)
        return self.made[root]

    def files(self, root: Path) -> dict[PurePosixPath, str]:
        return self.made[root].files if root in self.made else {}

    def every_file(self) -> dict[Path, dict[PurePosixPath, str]]:
        return {root: folder.files for root, folder in self.made.items() if folder.files}

    def ensured(self) -> list[Path]:
        return [root for root, folder in self.made.items() if folder.ensured]


class MemorySettings:
    """The `NotebookSettingsRepository`."""

    def __init__(self) -> None:
        self.saved: NotebookSettings | None = None

    async def load(self) -> NotebookSettings | None:
        return self.saved

    async def save(self, settings: NotebookSettings) -> None:
        self.saved = settings


class FakeWorker:
    """The members of the note-taking worker (Task 7) the service may use, recording calls."""

    def __init__(self) -> None:
        self.last_error: str | None = None
        self.state_rebuilt = False
        self.notes: list[tuple[Path, PurePosixPath]] = []
        self.requests: list[Path] = []
        self.recovered: list[Path] = []
        self.running = asyncio.Event()
        self.stopped = False

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None:
        self.notes.append((root, path))

    def enqueue_requests(self, root: Path) -> None:
        self.requests.append(root)

    async def recover(self, root: Path) -> None:
        self.recovered.append(root)

    async def run(self) -> None:
        self.running.set()
        try:
            await asyncio.Event().wait()  # forever, like the real one
        finally:
            self.stopped = True


def _sequential_ids() -> Callable[[], str]:
    """`id1`, `id2`, ...: the ids the service gives new requests, in a known order."""
    counter = itertools.count(1)
    return lambda: f"id{next(counter)}"


def _record(
    started: datetime = STARTED, said: str = "Yesterday I goed to an interview."
) -> SessionRecord:
    record = SessionRecord(started=started, level="B1", conversation_model=MODEL)
    record.learner("t1", said, "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    return record


def _done_note(started: datetime, summary: str) -> str:
    """A note the Notes pass completed, with the mistake every session here shares."""
    meta: dict[str, object] = {
        "type": "session",
        "started": started.isoformat(),
        "ended": (started + timedelta(minutes=20)).isoformat(),
        "level": "B1",
        "conversation_model": MODEL,
        "notes": "done",
        "notes_attempts": 0,
        "notes_error": None,
        "title": "Practising a job interview",
        "summary": summary,
        "topic": "job-interview",
        "mistakes": [
            {
                "key": "past-simple-irregular",
                "label": "Irregular past simple",
                "examples": ["I goed → I went"],
            }
        ],
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** Yesterday I goed there.\n\n")


def _state(**fields: object) -> str:
    return dump_state(NotebookState.model_validate(fields))


@pytest.fixture
def folders() -> Folders:
    return Folders()


@pytest.fixture
def repository() -> MemorySettings:
    return MemorySettings()


@pytest.fixture
def worker() -> FakeWorker:
    return FakeWorker()


@pytest.fixture
def gate() -> ProviderGate:
    return ProviderGate()


@pytest.fixture
def service(
    repository: MemorySettings, folders: Folders, worker: FakeWorker, gate: ProviderGate
) -> NotebookService:
    return NotebookService(
        repository=repository,
        folders=folders,
        default_folder=DEFAULT,
        worker=worker,
        gate=gate,
        now=lambda: NOW,
        new_id=_sequential_ids(),
    )


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """The api user's home, in a temp dir: `~` must never reach the developer's real one."""
    folder = tmp_path / "home"
    monkeypatch.setenv("HOME", str(folder))
    return folder


# ---------------------------------------------------------------- settings


async def test_view_starts_on_the_environment_folder(service: NotebookService) -> None:
    assert await service.view() == NotebookView(
        folder=str(DEFAULT),
        folder_source="environment",
        auto_material=False,
        pending_notes=0,
        pending_requests=0,
        failed_requests=[],
        last_error=None,
        state_rebuilt=False,
    )
    assert (await service.store()).root == DEFAULT
    assert await service.auto_material() is False


async def test_save_rejects_relative_and_expands_home(
    service: NotebookService, repository: MemorySettings, folders: Folders, home: Path
) -> None:
    with pytest.raises(InvalidFolderError) as raised:
        await service.save(NotebookSettings(folder="notes"))

    assert issubclass(InvalidFolderError, ValueError)
    assert raised.value.message == RELATIVE
    assert str(raised.value) == RELATIVE
    assert await repository.load() is None
    assert folders.ensured() == []

    view = await service.save(NotebookSettings(folder="~/notes/", auto_material=True))

    expected = str(Path.home() / "notes")
    assert expected == str(home / "notes")
    assert repository.saved == NotebookSettings(folder=expected, auto_material=True)
    assert folders.ensured() == [Path(expected)]
    assert view.folder == expected
    assert view.folder_source == "saved"
    assert view.auto_material is True
    assert await service.view() == view
    assert await service.auto_material() is True
    assert (await service.store()).root == Path(expected)


@pytest.mark.parametrize("folder", ["notes", "notes/", "./notes", "../notes", "learning/notes"])
async def test_save_rejects_every_relative_path(
    service: NotebookService, repository: MemorySettings, folders: Folders, folder: str
) -> None:
    with pytest.raises(InvalidFolderError) as raised:
        await service.save(NotebookSettings(folder=folder))

    assert raised.value.message == RELATIVE
    assert repository.saved is None
    assert folders.ensured() == []


@pytest.mark.parametrize(
    ("given", "under_home", "expected"),
    [
        ("~", True, ""),
        ("~/", True, ""),
        ("~/notes", True, "notes"),
        ("~/Documents/Learning English/", True, "Documents/Learning English"),
        ("/srv/learning", False, "/srv/learning"),
        ("/srv/learning/", False, "/srv/learning"),
    ],
)
async def test_save_expands_home_and_drops_the_trailing_separator(
    service: NotebookService,
    repository: MemorySettings,
    home: Path,
    given: str,
    under_home: bool,
    expected: str,
) -> None:
    folder = str(home / expected) if under_home else expected

    view = await service.save(NotebookSettings(folder=given))

    assert repository.saved == NotebookSettings(folder=folder)
    assert view.folder == folder
    assert view.folder_source == "saved"


async def test_save_reports_a_folder_that_cannot_be_used(
    service: NotebookService, repository: MemorySettings, folders: Folders
) -> None:
    folders(SAVED).unwritable = "Read-only file system"

    with pytest.raises(InvalidFolderError) as raised:
        await service.save(NotebookSettings(folder=str(SAVED)))

    assert raised.value.message == "The learning folder could not be used: Read-only file system."
    assert repository.saved is None
    assert (await service.view()).folder == str(DEFAULT)


async def test_save_none_goes_back_to_the_environment_folder(
    service: NotebookService, repository: MemorySettings
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED), auto_material=True)
    assert (await service.store()).root == SAVED

    view = await service.save(NotebookSettings(folder=None))

    assert repository.saved == NotebookSettings(folder=None, auto_material=False)
    assert view.folder == str(DEFAULT)
    assert view.folder_source == "environment"
    assert view.auto_material is False
    assert (await service.store()).root == DEFAULT


# ---------------------------------------------------------------- saving a conversation


async def test_save_session_writes_note_and_enqueues(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    record = _record()

    await service.save_session(record)

    assert folders.every_file() == {DEFAULT: {NOTE: render_session_note(record, NOW)}}
    meta = read_session_meta(NOTE, folders.files(DEFAULT)[NOTE])
    assert meta is not None
    assert meta.notes == "pending"
    assert folders(DEFAULT).guarded == [(NOTE, None)]  # only where no file is
    assert worker.notes == [(DEFAULT, NOTE)]
    view = await service.view()
    assert view.pending_notes == 1
    assert view.last_error is None


async def test_save_session_writes_to_the_saved_folder(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED))
    record = _record()

    await service.save_session(record)

    assert folders.every_file() == {SAVED: {NOTE: render_session_note(record, NOW)}}
    assert worker.notes == [(SAVED, NOTE)]
    assert (await service.view()).pending_notes == 1


async def test_save_session_skips_empty_conversation(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.tutor("t1", "Hi! What would you like to talk about?", interrupted=False)
    assert record.turns == ()  # a reply to no learner turn is dropped

    await service.save_session(record)

    assert folders.every_file() == {}
    assert worker.notes == []
    assert (await service.view()).last_error is None


async def test_same_minute_sessions_do_not_collide(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    first = _record(STARTED, "The first conversation.")
    second = _record(STARTED.replace(second=48), "The second one, in the same minute.")

    await service.save_session(first)
    await service.save_session(second)

    assert folders.files(DEFAULT) == {
        NOTE: render_session_note(first, NOW),
        NOTE_2: render_session_note(second, NOW),
    }
    assert worker.notes == [(DEFAULT, NOTE), (DEFAULT, NOTE_2)]
    assert (await service.view()).pending_notes == 2


async def test_save_session_never_overwrites_a_file_already_there(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    learners = "---\ntype: session\nstarted: 2026-12-01T15:30:00-03:00\n---\nMy own notes.\n"
    folders(DEFAULT).put(NOTE, learners)
    record = _record()

    await service.save_session(record)

    assert folders.files(DEFAULT) == {NOTE: learners, NOTE_2: render_session_note(record, NOW)}
    assert worker.notes == [(DEFAULT, NOTE_2)]


async def test_save_session_falls_back_to_default_folder(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED))
    folders(SAVED).unwritable = "Permission denied"
    record = _record()

    await service.save_session(record)  # never raises

    assert folders.every_file() == {DEFAULT: {NOTE: render_session_note(record, NOW)}}
    assert worker.notes == [(DEFAULT, NOTE)]
    view = await service.view()
    assert view.last_error == (
        f"The learning folder {SAVED} could not be written (Permission denied); "
        f"the note was saved in {DEFAULT} instead."
    )
    # The setting itself is kept: the drive may come back.
    assert view.folder == str(SAVED)
    assert view.folder_source == "saved"
    assert repository.saved == NotebookSettings(folder=str(SAVED))


async def test_fallback_through_the_local_folder_names_the_systems_reason(
    tmp_path: Path, repository: MemorySettings, worker: FakeWorker, gate: ProviderGate
) -> None:
    """The real adapter: a saved folder under a file (as a path from another machine might be)
    cannot be written, and the status says why in the system's own words."""
    blocker = tmp_path / "blocker"
    blocker.write_text("a file, not a folder\n", encoding="utf-8")
    saved = blocker / "learning"
    default = tmp_path / "notes"
    repository.saved = NotebookSettings(folder=str(saved))
    service = NotebookService(
        repository=repository,
        folders=LocalFolderStore,
        default_folder=default,
        worker=worker,
        gate=gate,
        now=lambda: NOW,
        new_id=_sequential_ids(),
    )
    record = _record()

    await service.save_session(record)

    assert (default / NOTE).read_text(encoding="utf-8") == render_session_note(record, NOW)
    assert worker.notes == [(default, NOTE)]
    assert (await service.view()).last_error == (
        f"The learning folder {saved} could not be written (Not a directory); "
        f"the note was saved in {default} instead."
    )


@pytest.mark.parametrize("saved", [False, True], ids=["environment-folder", "saved-folder-too"])
async def test_a_conversation_that_cannot_be_saved_anywhere_is_reported(
    service: NotebookService,
    repository: MemorySettings,
    folders: Folders,
    worker: FakeWorker,
    caplog: pytest.LogCaptureFixture,
    saved: bool,
) -> None:
    if saved:
        repository.saved = NotebookSettings(folder=str(SAVED))
        folders(SAVED).unwritable = "Permission denied"
    folders(DEFAULT).unwritable = "No space left on device"

    with caplog.at_level(logging.WARNING):
        await service.save_session(_record())  # never raises

    assert folders.every_file() == {}
    assert worker.notes == []
    assert (await service.view()).last_error == (
        "A conversation could not be saved: No space left on device."
    )
    assert any(entry.levelno >= logging.WARNING for entry in caplog.records)


# ---------------------------------------------------------------- status


async def test_view_counts_pending_notes_and_requests(
    service: NotebookService, folders: Folders
) -> None:
    folder = folders(DEFAULT)
    folder.put(NOTE, render_session_note(_record(), NOW))
    folder.put(NOTE_2, render_session_note(_record(STARTED.replace(second=50)), NOW))
    folder.put(PurePosixPath("sessions/2026-11-30-1000.md"), _done_note(STARTED, "Done."))
    folder.put(PurePosixPath("sessions/my-own-list.md"), "Words I like: thrilled, eager.\n")
    folder.put(
        STATE,
        _state(
            requests=[
                QueuedRequest(id="q1", text="phrasal verbs", source="conversation"),
                QueuedRequest(id="q2", text="guía de entrevistas", source="api", attempts=2),
            ],
            failed=[FailedRequest(id="f1", text="a song", error="The provider timed out.")],
        ),
    )

    view = await service.view()

    assert view.pending_notes == 2
    assert view.pending_requests == 2
    assert view.failed_requests == [
        FailedRequestView(id="f1", text="a song", error="The provider timed out.")
    ]


async def test_view_last_error_is_the_services_or_else_the_workers(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    worker.last_error = "The Notes task failed: the provider timed out."
    worker.state_rebuilt = True

    view = await service.view()

    assert view.last_error == "The Notes task failed: the provider timed out."
    assert view.state_rebuilt is True

    repository.saved = NotebookSettings(folder=str(SAVED))
    folders(SAVED).unwritable = "Permission denied"
    await service.save_session(_record())

    assert (await service.view()).last_error == (
        f"The learning folder {SAVED} could not be written (Permission denied); "
        f"the note was saved in {DEFAULT} instead."
    )


# ---------------------------------------------------------------- memory


async def test_memory_reads_folder(service: NotebookService, folders: Folders) -> None:
    folder = folders(DEFAULT)
    days = [STARTED - timedelta(days=back) for back in (3, 2, 1)]
    summaries = [
        "Hablaste de tu primer trabajo.",
        "Practicaste una entrevista de trabajo.",
        "Contaste tu experiencia en ventas.",
    ]
    for day, summary in zip(days, summaries, strict=True):
        folder.put(PurePosixPath(f"sessions/{day:%Y-%m-%d-%H%M}.md"), _done_note(day, summary))
    folder.put(NOTE, render_session_note(_record(), NOW))  # the newest, not done: no summary
    folder.put(
        PROGRESS,
        "---\n"
        "type: progress\n"
        "goals:\n"
        f"- id: g1\n  title: {INTERVIEW}\n  status: active\n  since: 2026-11-20\n"
        "- id: g2\n  title: Learn phrasal verbs\n  status: done\n  since: 2026-11-01\n"
        f"focus: {FOCUS}\n"
        "---\n\nMy own notes about goals.\n",
    )

    memory = await service.memory()

    assert memory.splitlines() == [
        HEADER,
        f"- Goals: {INTERVIEW}",
        f"- Focus: {FOCUS}",
        MISTAKES_LINE,
        f"- Last session: {summaries[-1]}",
    ]

    # A broken progress.md (the learner's typo) costs the goals, not the rest.
    folder.put(PROGRESS, f"---\ngoals: [{INTERVIEW}\n---\n")

    assert (await service.memory()).splitlines() == [
        HEADER,
        MISTAKES_LINE,
        f"- Last session: {summaries[-1]}",
    ]


async def test_memory_is_empty_with_nothing_to_say_or_an_unreadable_folder(
    service: NotebookService, folders: Folders
) -> None:
    assert await service.memory() == ""

    folder = folders(DEFAULT)
    folder.put(PurePosixPath("sessions/2026-11-30-1000.md"), _done_note(STARTED, "Done."))
    folder.unreadable = "Permission denied"

    assert await service.memory() == ""  # never raises


# ---------------------------------------------------------------- material requests


async def test_request_and_dismiss(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    view = await service.request_material("phrasal verbs")

    state = parse_state(folders.files(DEFAULT)[STATE])
    assert state.requests == [QueuedRequest(id="id1", text="phrasal verbs", source="api")]
    assert worker.requests == [DEFAULT]
    assert view.pending_requests == 1
    assert (await service.view()).pending_requests == 1

    with pytest.raises(UnknownRequestError):
        await service.dismiss("missing")

    assert issubclass(UnknownRequestError, LookupError)
    assert parse_state(folders.files(DEFAULT)[STATE]) == state


async def test_request_keeps_what_state_json_already_holds(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED))
    created = CreatedFile(
        path="exercises/articles.md", kind="exercises", key="articles", created=STARTED.date()
    )
    queued = QueuedRequest(id="q1", text="articles", source="conversation", attempts=1)
    failed = FailedRequest(id="f1", text="a song", error="The provider timed out.")
    folders(SAVED).put(STATE, _state(created=[created], requests=[queued], failed=[failed]))

    view = await service.request_material("guía de entrevistas")

    state = parse_state(folders.files(SAVED)[STATE])
    assert state.created == [created]
    assert state.failed == [failed]
    assert state.requests == [
        queued,
        QueuedRequest(id="id1", text="guía de entrevistas", source="api"),
    ]
    assert worker.requests == [SAVED]
    assert view.pending_requests == 2
    assert folders.files(DEFAULT) == {}


async def test_dismiss_removes_a_failed_request(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    created = CreatedFile(
        path="guides/work/interviews.md", kind="guide", key="interviews", created=STARTED.date()
    )
    queued = QueuedRequest(id="q1", text="articles", source="api")
    song = FailedRequest(id="f1", text="a song", error="The provider timed out.")
    poem = FailedRequest(id="f2", text="a poem", error="The answer was not valid JSON.")
    folders(DEFAULT).put(STATE, _state(created=[created], requests=[queued], failed=[song, poem]))

    view = await service.dismiss("f1")

    assert view.failed_requests == [
        FailedRequestView(id="f2", text="a poem", error="The answer was not valid JSON.")
    ]
    state = parse_state(folders.files(DEFAULT)[STATE])
    assert state.failed == [poem]
    assert state.requests == [queued]
    assert state.created == [created]
    assert worker.requests == []  # dismissing queues nothing

    with pytest.raises(UnknownRequestError):
        await service.dismiss("f1")  # already gone


# ---------------------------------------------------------------- the worker and the gate


async def test_start_recovers_the_folder_and_aclose_stops_the_worker(
    service: NotebookService, repository: MemorySettings, worker: FakeWorker
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED))

    await service.start()
    async with asyncio.timeout(1):
        await worker.running.wait()

    assert worker.recovered == [SAVED]
    assert not worker.stopped

    await service.aclose()

    assert worker.stopped


async def test_conversations_open_and_close_the_gate(
    service: NotebookService, gate: ProviderGate
) -> None:
    service.conversation_opened("environment")

    assert gate.busy("environment")
    assert not gate.busy("p1")

    service.conversation_closed("environment")

    assert not gate.busy("environment")


# ---------------------------------------------------------------- audit (Task 6)
#
# Deeper cases: the implementer's rulings (an unreadable folder in the view, when the status
# error clears), the anti-goal "a conversation that ended is lost", a broken `state.json`, the
# lifecycle, and a large folder.


def _service_with(
    *,
    repository: MemorySettings,
    worker: FakeWorker,
    folders: FolderStoreFactory | None = None,
    default: Path = DEFAULT,
) -> NotebookService:
    """A service on other collaborators than the fixtures' (the real adapter, odd workers)."""
    return NotebookService(
        repository=repository,
        folders=folders if folders is not None else Folders(),
        default_folder=default,
        worker=worker,
        gate=ProviderGate(),
        now=lambda: NOW,
        new_id=_sequential_ids(),
    )


def _note_with_keys(started: datetime, summary: str, keys: list[str]) -> str:
    """A done note whose mistakes have these keys (each label is its key, capitalised)."""
    meta: dict[str, object] = {
        "type": "session",
        "started": started.isoformat(),
        "ended": (started + timedelta(minutes=20)).isoformat(),
        "level": "B1",
        "conversation_model": MODEL,
        "notes": "done",
        "notes_attempts": 0,
        "notes_error": None,
        "title": "Practising",
        "summary": summary,
        "mistakes": [
            {"key": key, "label": key.replace("-", " ").capitalize(), "examples": [f"{key}!"]}
            for key in keys
        ],
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** Hello.\n\n")


class SettingsThatFail(MemorySettings):
    """The settings database failing `failures` times (a locked or broken database file)."""

    def __init__(self, failures: int) -> None:
        super().__init__()
        self.failures = failures

    async def load(self) -> NotebookSettings | None:
        if self.failures:
            self.failures -= 1
            raise sqlite3.OperationalError("database is locked")
        return await super().load()


# --- status: the view


async def test_view_reports_a_folder_that_cannot_be_read(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    """Ruling (Task 6): a folder that cannot be read is reported in `last_error`, with zero
    counts, instead of a 500 on `GET /v1/notebook`. It comes before the worker's error."""
    folder = folders(DEFAULT)
    folder.put(NOTE, render_session_note(_record(), NOW))
    folder.put(STATE, _state(requests=[QueuedRequest(id="q1", text="articles", source="api")]))
    folder.unreadable = "Permission denied"
    worker.last_error = "The Notes task failed: the provider timed out."

    assert await service.view() == NotebookView(
        folder=str(DEFAULT),
        folder_source="environment",
        auto_material=False,
        pending_notes=0,
        pending_requests=0,
        failed_requests=[],
        last_error=f"The learning folder {DEFAULT} cannot be read (Permission denied).",
        state_rebuilt=False,
    )

    folder.unreadable = None  # the drive is back

    view = await service.view()
    assert view.last_error == "The Notes task failed: the provider timed out."
    assert (view.pending_notes, view.pending_requests) == (1, 1)


async def test_view_survives_a_broken_state_json(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    """A `state.json` the learner broke by hand reads as an empty one (the worker rebuilds and
    reports it on its next pass); dismissing anything then finds nothing and writes nothing."""
    broken = '{"version": 1, "failed": [{"id": "f1", "text": "a song", "error": "Timed out."}]'
    folder = folders(DEFAULT)
    folder.put(NOTE, render_session_note(_record(), NOW))
    folder.put(STATE, broken)

    view = await service.view()

    assert view.pending_notes == 1
    assert view.pending_requests == 0
    assert view.failed_requests == []
    assert view.last_error is None

    with pytest.raises(UnknownRequestError) as raised:
        await service.dismiss("f1")

    assert raised.value.message == "No failed request with id f1."
    assert folder.files[STATE] == broken
    assert worker.requests == []


async def test_view_reports_a_folder_whose_sessions_lead_outside(
    tmp_path: Path, repository: MemorySettings, worker: FakeWorker
) -> None:
    """A vault whose `sessions` folder is a symlink to another drive: the adapter refuses every
    path through it (nothing outside the folder is read), and the view must say so, as for any
    folder that cannot be read, not answer 500 (which also fails `PUT` after a good save)."""
    saved, elsewhere = tmp_path / "vault", tmp_path / "elsewhere"
    saved.mkdir()
    elsewhere.mkdir()
    (elsewhere / "2026-12-01-1530.md").write_text(render_session_note(_record(), NOW), "utf-8")
    (saved / "sessions").symlink_to(elsewhere, target_is_directory=True)
    repository.saved = NotebookSettings(folder=str(saved))
    service = _service_with(
        repository=repository, worker=worker, folders=LocalFolderStore, default=tmp_path / "notes"
    )

    view = await service.view()

    assert view.folder == str(saved)
    assert view.pending_notes == 0
    assert view.last_error is not None
    assert view.last_error.startswith(f"The learning folder {saved} cannot be read")


# --- saving a conversation: never lost


async def test_save_session_falls_back_when_the_saved_folder_cannot_be_listed(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    """Listing `sessions/` is the first thing a save does; a folder that cannot even be read
    (permissions changed) falls back like one that cannot be written."""
    repository.saved = NotebookSettings(folder=str(SAVED))
    folders(SAVED).unreadable = "Permission denied"
    record = _record()

    await service.save_session(record)

    assert folders.every_file() == {DEFAULT: {NOTE: render_session_note(record, NOW)}}
    assert worker.notes == [(DEFAULT, NOTE)]
    assert (await service.view()).last_error == (
        f"The learning folder {SAVED} could not be written (Permission denied); "
        f"the note was saved in {DEFAULT} instead."
    )


async def test_save_session_falls_back_when_the_saved_folders_sessions_lead_outside(
    tmp_path: Path, repository: MemorySettings, worker: FakeWorker
) -> None:
    """Anti-goal: a conversation that ended is lost. The saved vault's `sessions` is a symlink
    to another drive, so the adapter refuses to write through it (nothing is written outside the
    folder). That folder cannot be written: the note goes to `VT_NOTES_DIR`, as the spec says
    for any saved folder that cannot be written, and the status says where and why."""
    saved, elsewhere, default = tmp_path / "vault", tmp_path / "elsewhere", tmp_path / "notes"
    saved.mkdir()
    elsewhere.mkdir()
    (saved / "sessions").symlink_to(elsewhere, target_is_directory=True)
    repository.saved = NotebookSettings(folder=str(saved))
    service = _service_with(
        repository=repository, worker=worker, folders=LocalFolderStore, default=default
    )
    record = _record()

    await service.save_session(record)  # never raises

    assert list(elsewhere.iterdir()) == []  # nothing written outside the folder
    assert (default / NOTE).read_text(encoding="utf-8") == render_session_note(record, NOW)
    assert worker.notes == [(default, NOTE)]
    last_error = (await service.view()).last_error
    assert last_error is not None
    assert last_error.startswith(f"The learning folder {saved} could not be written")
    assert last_error.endswith(f"the note was saved in {default} instead.")


async def test_conversations_ending_together_in_the_same_minute_are_all_saved(
    tmp_path: Path, repository: MemorySettings, worker: FakeWorker
) -> None:
    """Anti-goal: a conversation that ended is lost. Conversations started in the same minute
    and closed together (the api shutting down closes every socket at once; two windows) each
    pick a name from the same listing. With the real adapter, two guarded writes of one new name
    can both find it free, and the second replaces the first: every note must be on disk, each
    under its own name, and each queued once."""
    default = tmp_path / "notes"
    service = _service_with(
        repository=repository, worker=worker, folders=LocalFolderStore, default=default
    )
    records = [
        _record(STARTED.replace(second=second), f"Conversation number {number}.")
        for number, second in enumerate(range(5, 60, 9), start=1)  # seven of them
    ]

    await asyncio.gather(*(service.save_session(record) for record in records))

    sessions = default / "sessions"
    assert sorted(path.name for path in sessions.iterdir()) == sorted(
        ["2026-12-01-1530.md", *(f"2026-12-01-1530-{n}.md" for n in range(2, 8))]
    )
    assert sorted(path.read_text(encoding="utf-8") for path in sessions.iterdir()) == sorted(
        render_session_note(record, NOW) for record in records
    )
    queued = [path for _, path in worker.notes]
    assert len(queued) == len(set(queued)) == len(records) == 7
    assert (await service.view()).last_error is None


class AppearingFolder(MemoryFolder):
    """A folder where the note's name is taken right after `sessions/` was listed: the learner
    (or another api) wrote a file under it in the meantime."""

    def __init__(self, root: Path, appears: PurePosixPath, text: str) -> None:
        super().__init__(root)
        self._appears: tuple[PurePosixPath, str] | None = (appears, text)

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        listed = await super().list(directory, recursive=recursive)
        if self._appears is not None:
            self.put(*self._appears)
            self._appears = None
        return listed


async def test_a_file_that_appears_while_saving_is_never_overwritten(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    """Ruling (Task 6): a name taken between listing and writing is not overwritten; the next
    free name is used."""
    learners = "My own notes, saved a moment ago.\n"
    folders.made[DEFAULT] = AppearingFolder(DEFAULT, NOTE, learners)
    record = _record()

    await service.save_session(record)

    assert folders.files(DEFAULT) == {NOTE: learners, NOTE_2: render_session_note(record, NOW)}
    assert folders(DEFAULT).guarded == [(NOTE, None), (NOTE_2, None)]
    assert worker.notes == [(DEFAULT, NOTE_2)]
    assert (await service.view()).last_error is None


class CrowdedFolder(MemoryFolder):
    """A folder where every name the service tries is taken by the time it writes."""

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        self.guarded.append((path, expected))
        return False


async def test_a_folder_with_no_free_name_gives_up(
    service: NotebookService,
    folders: Folders,
    worker: FakeWorker,
    caplog: pytest.LogCaptureFixture,
) -> None:
    """The retries are bounded, each tries a new name, nothing is overwritten or queued, and the
    status says the conversation was not saved."""
    folders.made[DEFAULT] = CrowdedFolder(DEFAULT)

    with caplog.at_level(logging.WARNING):
        await service.save_session(_record())  # never raises

    tried = [path for path, _ in folders(DEFAULT).guarded]
    assert 1 < len(tried) == len(set(tried))
    assert all(expected is None for _, expected in folders(DEFAULT).guarded)
    assert folders.every_file() == {}
    assert worker.notes == []
    last_error = (await service.view()).last_error
    assert last_error is not None
    assert last_error.startswith("A conversation could not be saved: ")
    assert any(entry.levelno >= logging.WARNING for entry in caplog.records)


async def test_the_status_sentence_ends_in_one_period(
    service: NotebookService, folders: Folders
) -> None:
    """`f"…: {reason}."` around a reason that is a sentence already gives "note.." in Settings
    ("No free name for the note." is one)."""
    folders.made[DEFAULT] = CrowdedFolder(DEFAULT)

    await service.save_session(_record())

    last_error = (await service.view()).last_error
    assert last_error is not None
    assert not last_error.endswith("..")


async def test_a_saved_folder_with_no_free_name_falls_back(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    repository.saved = NotebookSettings(folder=str(SAVED))
    folders.made[SAVED] = CrowdedFolder(SAVED)
    record = _record()

    await service.save_session(record)

    assert folders.every_file() == {DEFAULT: {NOTE: render_session_note(record, NOW)}}
    assert worker.notes == [(DEFAULT, NOTE)]
    last_error = (await service.view()).last_error
    assert last_error is not None
    assert last_error.startswith(f"The learning folder {SAVED} could not be written (")
    assert last_error.endswith(f"the note was saved in {DEFAULT} instead.")


class ListingFolder(MemoryFolder):
    """Counts the listings of `sessions/`: one per attempt to save a note."""

    listed = 0

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        self.listed += 1
        return await super().list(directory, recursive=recursive)


async def test_a_saved_folder_that_is_the_default_is_not_tried_twice(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    """The learner saved `VT_NOTES_DIR` itself (with a trailing slash): there is nowhere else to
    go, and the status does not claim the note went to the same folder "instead"."""
    repository.saved = NotebookSettings(folder=f"{DEFAULT}/")
    listing = ListingFolder(DEFAULT)
    listing.unwritable = "No space left on device"
    folders.made[DEFAULT] = listing

    await service.save_session(_record())

    assert listing.listed == 1  # one attempt: the same folder is not tried again
    assert folders.every_file() == {}
    assert worker.notes == []
    assert (await service.view()).last_error == (
        "A conversation could not be saved: No space left on device."
    )


async def test_save_session_still_saves_when_the_settings_cannot_be_read(
    repository: MemorySettings, worker: FakeWorker, caplog: pytest.LogCaptureFixture
) -> None:
    """Anti-goal: a conversation that ended is lost. The spec allows a loss only when the
    fallback folder fails too: a settings database that cannot be read (locked, broken) must
    not take the conversation with it while `VT_NOTES_DIR` can be written."""
    settings = SettingsThatFail(failures=1)
    settings.saved = NotebookSettings(folder=str(SAVED))
    folders = Folders()
    service = _service_with(repository=settings, worker=worker, folders=folders)
    record = _record()

    with caplog.at_level(logging.WARNING):
        await service.save_session(record)  # never raises

    assert folders.files(DEFAULT) == {NOTE: render_session_note(record, NOW)}
    assert worker.notes == [(DEFAULT, NOTE)]
    last_error = (await service.view()).last_error
    assert last_error is not None
    assert str(DEFAULT) in last_error
    assert any(entry.levelno >= logging.WARNING for entry in caplog.records)


class RefusingWorker(FakeWorker):
    """A worker whose queue refuses the job (full, or already stopped)."""

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None:
        msg = "the note-taking queue is full"
        raise RuntimeError(msg)


async def test_a_job_that_cannot_be_queued_never_raises_and_keeps_the_note(
    repository: MemorySettings, caplog: pytest.LogCaptureFixture
) -> None:
    """The note is on disk before the Notes job is queued; a refused job neither raises out of
    the closed conversation nor takes the note away (pending notes are recovered at start)."""
    folders = Folders()
    service = _service_with(repository=repository, worker=RefusingWorker(), folders=folders)
    record = _record()

    with caplog.at_level(logging.WARNING):
        await service.save_session(record)  # never raises

    assert folders.files(DEFAULT) == {NOTE: render_session_note(record, NOW)}
    assert (await service.view()).pending_notes == 1
    assert any(entry.levelno >= logging.WARNING for entry in caplog.records)


async def test_the_status_error_clears_once_a_note_is_saved_again(
    service: NotebookService, repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    """Ruling (Task 6): the service's own error (fallback, or not saved) clears on the next note
    saved in the folder in use; until then it comes before the worker's."""
    worker.last_error = "The Notes task failed: the provider timed out."
    repository.saved = NotebookSettings(folder=str(SAVED))
    folders(SAVED).unwritable = "Permission denied"
    fallback = (
        f"The learning folder {SAVED} could not be written (Permission denied); "
        f"the note was saved in {DEFAULT} instead."
    )

    await service.save_session(_record(STARTED, "First."))
    assert (await service.view()).last_error == fallback

    silent = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    await service.save_session(silent)  # nothing said: nothing saved, nothing cleared
    assert (await service.view()).last_error == fallback

    folders(DEFAULT).unwritable = "No space left on device"
    await service.save_session(_record(STARTED, "Second."))
    assert (await service.view()).last_error == (
        "A conversation could not be saved: No space left on device."
    )

    folders(SAVED).unwritable = None  # the drive is back
    record = _record(STARTED.replace(hour=16), "Third.")
    await service.save_session(record)

    assert folders.files(SAVED) == {
        PurePosixPath("sessions/2026-12-01-1630.md"): render_session_note(record, NOW)
    }
    assert (await service.view()).last_error == worker.last_error


async def test_the_default_clock_and_ids(
    repository: MemorySettings, folders: Folders, worker: FakeWorker
) -> None:
    """Without a clock, a note ends at the api's local time (with its offset); without an id
    maker, requests get random hex ids."""
    service = NotebookService(
        repository=repository,
        folders=folders,
        default_folder=DEFAULT,
        worker=worker,
        gate=ProviderGate(),
    )
    before = datetime.now().astimezone().replace(microsecond=0)

    await service.save_session(_record())
    await service.request_material("phrasal verbs")

    after = datetime.now().astimezone()
    meta, _ = split_front_matter(folders.files(DEFAULT)[NOTE])
    ended = datetime.fromisoformat(str(meta["ended"]))
    assert ended.utcoffset() == after.utcoffset()
    assert before <= ended <= after
    (request,) = parse_state(folders.files(DEFAULT)[STATE]).requests
    assert re.fullmatch(r"[0-9a-f]{32}", request.id)


# --- memory


async def test_memory_never_raises_when_the_settings_cannot_be_read(
    worker: FakeWorker, caplog: pytest.LogCaptureFixture
) -> None:
    """`memory()` never raises (`""` on any error): a conversation must start even when the
    settings database is locked."""
    folders = Folders()
    folders(DEFAULT).put(NOTE, _done_note(STARTED, "Done."))
    service = _service_with(repository=SettingsThatFail(failures=1), worker=worker, folders=folders)

    with caplog.at_level(logging.WARNING):
        assert await service.memory() == ""


async def test_memory_of_a_large_folder_stays_within_its_cap(
    service: NotebookService, folders: Folders
) -> None:
    """Months of practice: 60 notes, 30 mistake keys, a dozen long goals, a long last summary
    and some of the learner's own files in `sessions/`. The block keeps its limits."""
    folder = folders(DEFAULT)
    first = STARTED - timedelta(days=60)
    for day in range(60):
        started = first + timedelta(days=day)
        keys = ["past-simple-irregular", f"topic-{day % 30:02d}"]
        folder.put(
            PurePosixPath(f"sessions/{started:%Y-%m-%d-%H%M}.md"),
            _note_with_keys(started, f"Session {day}.", keys),
        )
    newest = STARTED - timedelta(hours=1)
    long_summary = "Hablaste de tu trabajo. " * 150
    folder.put(NOTE, _note_with_keys(newest, long_summary, ["articles"]))
    folder.put(PurePosixPath("sessions/my-own-list.md"), "Words I like: thrilled, eager.\n")
    folder.put(PurePosixPath("sessions/broken.md"), "---\ntype: [session\n---\n")
    folder.put(PurePosixPath("sessions/index.json"), "{}")
    goals = "".join(
        f"- id: g{n}\n  title: Goal {n:02d} {'x' * 180}\n  status: active\n  since: 2026-11-01\n"
        for n in range(12)
    )
    folder.put(PROGRESS, f"---\ntype: progress\ngoals:\n{goals}focus: {FOCUS}\n---\n")

    memory = await service.memory()

    assert len(memory) <= MEMORY_MAX_CHARS
    lines = memory.splitlines()
    assert lines[0] == HEADER
    goals_line = next(line for line in lines if line.startswith("- Goals: "))
    assert goals_line.count("Goal ") == 5
    assert f"- Focus: {FOCUS}" in lines
    mistakes = next(line for line in lines if line.startswith("- Recurring mistakes: "))
    assert mistakes.startswith("- Recurring mistakes: Past simple irregular (60 sessions); ")
    assert mistakes.count(" sessions)") + mistakes.count(" session)") == 5
    assert lines[-1].startswith("- Last session: Hablaste de tu trabajo.")


async def test_memory_takes_the_newest_done_summary_by_start_time(
    service: NotebookService, folders: Folders
) -> None:
    """The learner renamed their notes, so file names no longer follow the dates: the last
    session is the latest `started` with `notes: done`."""
    folder = folders(DEFAULT)
    folder.put(PurePosixPath("sessions/aa-latest.md"), _done_note(STARTED, "The latest."))
    folder.put(
        PurePosixPath("sessions/zz-oldest.md"),
        _done_note(STARTED - timedelta(days=9), "The oldest."),
    )
    folder.put(
        PurePosixPath("sessions/mm-middle.md"),
        _done_note(STARTED - timedelta(days=2), "The middle one."),
    )
    folder.put(NOTE_2, render_session_note(_record(STARTED + timedelta(days=1)), NOW))  # pending

    lines = (await service.memory()).splitlines()

    assert lines[-1] == "- Last session: The latest."


# --- material requests


async def test_request_on_a_broken_state_json_is_queued_and_the_rebuild_reported(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    """Spec (`.tutor/state.json`): a broken file is rebuilt (nothing counts as deleted) and the
    agent reports that it was rebuilt. Here the service rebuilds it to queue the request, so the
    worker never sees the broken file: unless the service says so, the learner's failed requests
    and the agent's records vanish without a word. The request itself is never refused."""
    folder = folders(DEFAULT)
    folder.put(
        STATE,
        '{"version": 1, "failed": [{"id": "f1", "text": "a song", "error": "Timed out."}],\n'
        '"requests": []',  # a hand edit that lost the closing brace
    )

    view = await service.request_material("phrasal verbs")

    state = parse_state(folder.files[STATE])
    assert state.requests == [QueuedRequest(id="id1", text="phrasal verbs", source="api")]
    assert worker.requests == [DEFAULT]
    assert view.pending_requests == 1
    assert view.state_rebuilt is True
    assert (await service.view()).state_rebuilt is True


async def test_request_material_propagates_a_folder_that_cannot_be_written(
    service: NotebookService, folders: Folders, worker: FakeWorker
) -> None:
    """A request that cannot be stored is not reported as queued, and the worker gets no job."""
    folders(DEFAULT).unwritable = "Read-only file system"

    with pytest.raises(FolderUnavailableError):
        await service.request_material("phrasal verbs")

    assert worker.requests == []
    assert folders.every_file() == {}


# --- lifecycle


class CountingWorker(FakeWorker):
    """Counts the `run()` loops that are going, keeping each task to stop any left behind."""

    def __init__(self) -> None:
        super().__init__()
        self.loops: list[asyncio.Task[object]] = []

    @property
    def going(self) -> int:
        return sum(not loop.done() for loop in self.loops)

    async def run(self) -> None:
        task = asyncio.current_task()
        assert task is not None
        self.loops.append(task)
        await super().run()

    async def stop_leftovers(self) -> None:
        for loop in self.loops:
            loop.cancel()
        await asyncio.gather(*self.loops, return_exceptions=True)


async def _settle() -> None:
    for _ in range(10):
        await asyncio.sleep(0)


async def test_aclose_before_start_and_twice_is_harmless(service: NotebookService) -> None:
    await service.aclose()  # never started

    await service.start()
    await service.aclose()
    await service.aclose()  # already stopped


async def test_start_twice_runs_one_worker(repository: MemorySettings) -> None:
    """Spec: one worker, one job at a time. A second `start()` must not leave a second loop
    that `aclose()` never stops (two loops would race on the same files)."""
    worker = CountingWorker()
    service = _service_with(repository=repository, worker=worker)
    try:
        await service.start()
        await service.start()
        await _settle()

        assert worker.going == 1

        await service.aclose()

        assert worker.going == 0
    finally:
        await worker.stop_leftovers()


class UnrecoverableWorker(FakeWorker):
    async def recover(self, root: Path) -> None:
        self.recovered.append(root)
        raise FolderUnavailableError(
            "The learning folder could not be read: Permission denied.", reason="Permission denied"
        )


async def test_start_runs_the_worker_even_when_recovery_fails(
    repository: MemorySettings,
) -> None:
    """The saved folder cannot be read when the api starts (a drive with changed permissions):
    the api must still start, or the learner cannot even reach Settings to change the folder.
    The worker runs; new conversations still fall back to `VT_NOTES_DIR`."""
    repository.saved = NotebookSettings(folder=str(SAVED))
    worker = UnrecoverableWorker()
    service = _service_with(repository=repository, worker=worker)
    try:
        await service.start()  # never raises
        async with asyncio.timeout(1):
            await worker.running.wait()

        assert worker.recovered == [SAVED]
    finally:
        await service.aclose()


# ---------------------------------------------------------------- the read cache (library Task 2)
#
# Anti-goal: "The library makes conversations slower". The Settings status, the tutor's memory
# at a conversation's start and the library all read the session notes through one shared
# cache: a session note is read again only when its stamp changed.


class ReadCountingFolder(MemoryFolder):
    """Counts the reads of each file."""

    def __init__(self, root: Path) -> None:
        super().__init__(root)
        self.reads: Counter[PurePosixPath] = Counter()

    async def read(self, path: PurePosixPath) -> FileText | None:
        self.reads[path] += 1
        return await super().read(path)

    def session_reads(self) -> dict[PurePosixPath, int]:
        return {path: count for path, count in self.reads.items() if path.parent == NOTE.parent}


async def test_session_metas_use_the_cache(
    repository: MemorySettings, worker: FakeWorker, gate: ProviderGate
) -> None:
    """The cache given is the one used, shared with the library's readers: after one of them
    warmed it, `view()` twice and then `memory()` read no session file again; the learner's own
    file in `sessions/` is not read again either. Once the note-taker completes a note, that note
    alone is read once more."""
    from vt_api.services.folder_cache import FolderCache

    folder = ReadCountingFolder(DEFAULT)
    folders = Folders()
    folders.made[DEFAULT] = folder
    older = PurePosixPath("sessions/2026-11-30-1000.md")
    own = PurePosixPath("sessions/my-own-list.md")
    folder.put(older, _done_note(STARTED - timedelta(days=1), "Practicaste una entrevista."))
    folder.put(NOTE, render_session_note(_record(), NOW))
    folder.put(own, "Words I like: thrilled, eager.\n")
    cache = FolderCache()
    warmed = await session_metas(folder, cache)  # the library's panel, say
    service = NotebookService(
        repository=repository,
        folders=folders,
        default_folder=DEFAULT,
        worker=worker,
        gate=gate,
        now=lambda: NOW,
        new_id=_sequential_ids(),
        cache=cache,
    )

    first = await service.view()
    second = await service.view()
    memory = await service.memory()

    assert sorted(meta.path for meta in warmed) == [older, NOTE]
    assert first.pending_notes == second.pending_notes == 1
    assert memory.splitlines()[-1] == "- Last session: Practicaste una entrevista."
    assert folder.session_reads() == {older: 1, NOTE: 1, own: 1}

    folder.put(NOTE, _done_note(STARTED, "Hablaste de tu primer trabajo."))

    assert (await service.view()).pending_notes == 0
    assert (await service.memory()).splitlines()[-1] == (
        "- Last session: Hablaste de tu primer trabajo."
    )
    assert folder.session_reads() == {older: 1, NOTE: 2, own: 1}


async def test_the_service_keeps_a_cache_of_its_own(
    service: NotebookService, folders: Folders
) -> None:
    """Without a cache given, the service makes one and keeps it: the second look at the folder
    reads nothing again."""
    folder = ReadCountingFolder(DEFAULT)
    folders.made[DEFAULT] = folder
    folder.put(NOTE, render_session_note(_record(), NOW))

    assert (await service.view()).pending_notes == 1
    assert (await service.view()).pending_notes == 1
    assert await service.memory() == ""

    assert folder.session_reads() == {NOTE: 1}


async def test_the_status_never_shows_the_old_folders_notes(
    service: NotebookService, repository: MemorySettings, folders: Folders
) -> None:
    """Review Focus 5: the folder is switched in Settings while the cache is warm. The status and
    the memory then count only the new folder's notes, though both hold the same names."""
    folders(DEFAULT).put(NOTE, render_session_note(_record(), NOW))
    folders(SAVED).put(NOTE, _done_note(STARTED, "En la carpeta nueva."))
    assert (await service.view()).pending_notes == 1
    assert await service.memory() == ""

    repository.saved = NotebookSettings(folder=str(SAVED))

    assert (await service.view()).pending_notes == 0
    assert (await service.memory()).splitlines()[-1] == "- Last session: En la carpeta nueva."


# ---------------------------------------------------------------- the folder browser (library)


class RecordingBrowser:
    """The folder browser: lists every folder asked for as empty, except those in `refused`,
    which it cannot read. Records what it was asked for."""

    def __init__(self, refused: frozenset[Path] = frozenset()) -> None:
        self.asked: list[Path] = []
        self._refused = refused

    async def listing(self, path: Path) -> tuple[Path, Path | None, builtins.list[str]]:
        self.asked.append(path)
        if path in self._refused:
            raise ports.FolderNotListableError(path, "Permission denied")
        return path, path.parent, []


def _browsing(
    repository: MemorySettings, worker: FakeWorker, browser: RecordingBrowser | None
) -> NotebookService:
    return NotebookService(
        repository=repository,
        folders=Folders(),
        default_folder=DEFAULT,
        worker=worker,
        gate=ProviderGate(),
        browser=browser,
    )


@pytest.mark.parametrize("path", [None, "/srv", "~"])
async def test_folders_without_a_browser_cannot_be_listed(
    service: NotebookService, path: str | None
) -> None:
    """A service built without a folder browser answers the route's 422, never a 500."""
    with pytest.raises(ports.FolderNotListableError) as refused:
        await service.folders(path)

    assert "Browsing folders is not available" in refused.value.message


@pytest.mark.parametrize(
    ("given", "listed"),
    [("~", ""), ("~/Documents", "Documents"), ("~/", "")],
    ids=["home", "inside-home", "home-slash"],
)
async def test_folders_expand_the_api_users_home(
    repository: MemorySettings, worker: FakeWorker, home: Path, given: str, listed: str
) -> None:
    browser = RecordingBrowser()

    listing = await _browsing(repository, worker, browser).folders(given)

    expected = home / listed if listed else home
    assert browser.asked == [expected]
    assert listing.path == str(expected)


async def test_folders_of_an_unknown_users_home_cannot_be_listed(
    repository: MemorySettings, worker: FakeWorker, home: Path
) -> None:
    """`~someone` with no such user: the reason, and no other folder listed instead."""
    browser = RecordingBrowser()

    with pytest.raises(ports.FolderNotListableError) as refused:
        await _browsing(repository, worker, browser).folders("~no-such-user-for-the-tests")

    assert "~no-such-user-for-the-tests" in refused.value.message
    assert browser.asked == []


async def test_folders_of_a_relative_path_start_where_the_api_runs(
    repository: MemorySettings,
    worker: FakeWorker,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.chdir(tmp_path)
    browser = RecordingBrowser()

    listing = await _browsing(repository, worker, browser).folders("data/notes")

    assert browser.asked == [tmp_path / "data/notes"]
    assert listing.path == str(tmp_path / "data/notes")


async def test_folders_without_a_path_fall_back_to_home_only_then(
    repository: MemorySettings, worker: FakeWorker, home: Path
) -> None:
    """No path: the folder in use, else home. A path given that cannot be read is the 422 with
    its reason, never a listing of somewhere else."""
    browser = RecordingBrowser(refused=frozenset({DEFAULT}))
    service = _browsing(repository, worker, browser)

    started = await service.folders(None)
    with pytest.raises(ports.FolderNotListableError):
        await service.folders(str(DEFAULT))

    assert started.path == str(home)
    assert browser.asked == [DEFAULT, home, DEFAULT]


async def test_folders_without_a_path_start_at_the_saved_folder(
    repository: MemorySettings, worker: FakeWorker, home: Path
) -> None:
    browser = RecordingBrowser()
    repository.saved = NotebookSettings(folder=str(SAVED))

    listing = await _browsing(repository, worker, browser).folders(None)

    assert browser.asked == [SAVED]
    assert (listing.path, listing.parent, listing.folders) == (str(SAVED), str(SAVED.parent), [])
