"""The library service (spec: "The tree", "The panel and index", "Exercises in reading mode",
"API", "Concurrency and the agent's records"; plan: Task 4, "Rules the service owns").

`LibraryService` turns the folder in use into the library's views (the tree, a file, search, the
panel's figures) and makes its writes: guarded edits, new folders, renames within a folder,
deletions to `.trash/` and "Check answers". The folder is real (`LocalFolderStore` on a temp
dir), so stamps, moves and the trash are the adapter's own; the note-taking worker is a fake that
records what it is handed and answers `checking`/`check_error` from what it was told.
"""

import asyncio
import json
import os
import time
from collections.abc import Awaitable
from datetime import UTC, date, datetime, timedelta, timezone
from pathlib import Path, PurePosixPath
from typing import Literal

import pytest

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.library.notes import version_of
from vt_api.domain.library.paths import PROTECTED_REASON, LibraryPathError
from vt_api.domain.notebook.exercises import ExerciseItem, ExerciseSet, append_set
from vt_api.domain.notebook.frontmatter import FrontMatterError, split_front_matter
from vt_api.domain.notebook.progress import BrokenProgressError, read_progress
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    MaterialKind,
    NotebookState,
    dump_state,
    parse_state,
    reconcile,
    was_deleted,
)
from vt_api.services.library import (
    LibraryConflictError,
    LibraryExistsError,
    LibraryNotFoundError,
    LibraryProtectedError,
    LibraryService,
    LibraryWorker,
)
from vt_api.services.notebook import NotebookService
from vt_api.services.provider_gate import ProviderGate
from vt_contracts.library import (
    Dashboard,
    ExerciseItemView,
    ExerciseStats,
    FileWrite,
    GoalView,
    LibraryFile,
    MistakeView,
    MoveRequest,
    MoveResult,
    Protection,
    SearchResult,
    SearchSnippet,
    TrashResult,
)
from vt_contracts.notebook import NotebookSettings

BUENOS_AIRES = timezone(timedelta(hours=-3))
NOW = datetime(2026, 12, 2, 12, 0, tzinfo=BUENOS_AIRES)
"""The api's clock: Wednesday 2026-12-02, noon. The week began on Monday 2026-11-30."""

STATE = Path(".tutor/state.json")
PROTECTED = Protection(rename=PROTECTED_REASON, delete=PROTECTED_REASON)
FREE = Protection(rename=None, delete=None)
RENAME_KEEPS_FOLDER = "Rename keeps an entry in its folder."

LOCK_WAIT_S = 0.3
"""How long a call is given to show that it waits for `state.json`'s lock: far longer than any
of these temp-dir operations takes when it does not wait."""

MTIME_S = 1_796_083_200
"""2026-12-01 00:00 UTC: a modification time given to files by hand."""
PROSE = (
    "La guía de entrevistas: practicá el pasado simple. Ayer fui al cine y comí pochoclo. "
    "Yesterday I went to the cinema and ate popcorn.\n"
)
"""A line of a learner's note: accented, so folding has work to do."""
BIG_NOTES = 24
BIG_NOTE_CHARS = 50_000
"""A big library for search: 24 long notes, over a million characters. Few files and long
ones, so that reading them is a small part of a search that folds them."""

EXERCISES = "exercises/past-simple-irregular.md"
PAST_SIMPLE = ExerciseSet(
    title="Irregular past simple",
    items=[
        ExerciseItem(prompt="Yesterday I ____ to the cinema.", answers=["went"]),
        ExerciseItem(prompt="She ____ a cake last week.", answers=["made"]),
        ExerciseItem(prompt="We ____ the film twice.", answers=["saw"]),
        ExerciseItem(prompt="They ____ home late.", answers=["came"]),
        ExerciseItem(prompt="He ____ his keys.", answers=["lost"]),
    ],
)


# ---------------------------------------------------------------- fakes


class MemorySettings:
    """The `NotebookSettingsRepository`: nothing saved means the folder is `VT_NOTES_DIR`."""

    def __init__(self) -> None:
        self.saved: NotebookSettings | None = None

    async def load(self) -> NotebookSettings | None:
        return self.saved

    async def save(self, settings: NotebookSettings) -> None:
        self.saved = settings


class FakeWorker:
    """The note-taking worker, as both the notebook service and the library use it. It records
    what it is handed; `checking` lists the checks it was handed (it never runs them), and
    `errors` is what `check_error` answers."""

    def __init__(self) -> None:
        self.last_error: str | None = None
        self.state_rebuilt = False
        self.notes: list[tuple[Path, PurePosixPath]] = []
        self.checks: list[tuple[Path, PurePosixPath]] = []
        self.errors: dict[tuple[Path, PurePosixPath], str] = {}

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None:
        self.notes.append((root, path))

    def enqueue_requests(self, root: Path) -> None:
        raise AssertionError("the library never queues material requests")

    async def recover(self, root: Path) -> None:
        raise AssertionError("the library never recovers the queue")

    async def run(self) -> None:
        raise AssertionError("the library never runs the worker")

    def enqueue_check(self, root: Path, path: PurePosixPath) -> None:
        self.checks.append((root, path))

    def checking(self, root: Path) -> frozenset[PurePosixPath]:
        return frozenset(path for where, path in self.checks if where == root)

    def check_error(self, root: Path, path: PurePosixPath) -> str | None:
        return self.errors.get((root, path))


def _as_library_worker(worker: FakeWorker) -> LibraryWorker:
    """The fake is a `LibraryWorker` (checked by mypy)."""
    return worker


# ---------------------------------------------------------------- fixtures


@pytest.fixture
def folder(tmp_path: Path) -> Path:
    """`VT_NOTES_DIR`: the folder in use while none is saved. Not created beforehand."""
    return tmp_path / "notes"


@pytest.fixture
def worker() -> FakeWorker:
    return FakeWorker()


@pytest.fixture
def repository() -> MemorySettings:
    return MemorySettings()


@pytest.fixture
def notebook(folder: Path, worker: FakeWorker, repository: MemorySettings) -> NotebookService:
    return NotebookService(
        repository=repository,
        folders=LocalFolderStore,
        default_folder=folder,
        worker=worker,
        gate=ProviderGate(),
        now=lambda: NOW,
    )


@pytest.fixture
def library(notebook: NotebookService, worker: FakeWorker) -> LibraryService:
    return LibraryService(
        notebook=notebook,
        worker=_as_library_worker(worker),
        cache=notebook.cache,
        now=lambda: NOW,
    )


# ---------------------------------------------------------------- helpers


def _put(folder: Path, path: str, text: str, *, mtime_s: int | None = None) -> Path:
    """A file the learner, Obsidian or the agent left in the folder."""
    target = folder / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")
    if mtime_s is not None:
        os.utime(target, ns=(mtime_s * 1_000_000_000, mtime_s * 1_000_000_000))
    return target


def _write_state(folder: Path, state: NotebookState) -> None:
    _put(folder, str(STATE), dump_state(state))


def _read_state(folder: Path) -> NotebookState:
    return parse_state((folder / STATE).read_text(encoding="utf-8"))


def _version(target: Path) -> str:
    status = target.stat()
    return version_of(status.st_mtime_ns, status.st_size)


def _session(
    started: str,
    *,
    ended: str | None = None,
    notes: str = "done",
    title: str | None = None,
    mistakes: tuple[tuple[str, str], ...] = (),
) -> str:
    """A session note written by hand (as Obsidian would): timestamps as YAML gives them,
    unquoted, unless the caller quotes them as the api does."""
    lines = ["---", "type: session", f"started: {started}"]
    if ended is not None:
        lines.append(f"ended: {ended}")
    lines += ["level: B1", f"notes: {notes}", "notes_attempts: 0"]
    if title is not None:
        lines.append(f"title: {title}")
    if mistakes:
        lines.append("mistakes:")
        for key, label in mistakes:
            lines += [f"- key: {key}", f"  label: {label}", "  examples: []"]
    lines += ["---", "", "## Conversation", "", "**You:** Yesterday I goed to an interview.", ""]
    return "\n".join(lines)


def _exercises() -> tuple[str, list[ExerciseItemRecord]]:
    """The agent's exercise file for `past-simple-irregular`, as written (every blank empty),
    and its records."""
    return append_set(
        None,
        key="past-simple-irregular",
        exercises=PAST_SIMPLE,
        set_number=1,
        today=date(2026, 12, 1),
    )


def _filled_exercises() -> tuple[str, list[ExerciseItemRecord]]:
    """The exercise file after the learner worked on it:
    1. an exact answer ("Went": case is ignored);
    2. a wrong answer a model must judge ("maked");
    3. still blank;
    4. filled and already followed by a verdict line (Obsidian, or an earlier check);
    5. filled, judged in `state.json`."""
    text, records = _exercises()
    text = text.replace("1. Yesterday I ____ to the cinema.", "1. Yesterday I Went to the cinema.")
    text = text.replace("2. She ____ a cake last week.", "2. She maked a cake last week.")
    text = text.replace("4. They ____ home late.", "4. They came home late.\n   ✓")
    text = text.replace("5. He ____ his keys.", "5. He lost his keys.")
    records[4] = records[4].model_copy(update={"verdict": "right"})
    return text, records


def _created(path: str, kind: MaterialKind = "guide", key: str = "past-simple") -> CreatedFile:
    return CreatedFile(path=path, kind=kind, key=key, created=date(2026, 12, 1))


async def _existing(folder: Path) -> set[str]:
    """What the note-taker's reconciliation sees as existing (as the worker lists it)."""
    store = LocalFolderStore(folder)
    return {str(path) for path in await store.list(PurePosixPath("."), recursive=True)}


async def _waits_for_the_lock(task: asyncio.Task[object]) -> bool:
    done, _ = await asyncio.wait({task}, timeout=LOCK_WAIT_S)
    return not done


# ---------------------------------------------------------------- the tree


async def test_tree_lists_folders_and_notes_with_their_protection(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))
    _put(folder, EXERCISES, _exercises()[0])
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, "progress.md", "---\ntype: progress\n---\n")
    _put(folder, "notes/a.md", "# A\n")
    _put(folder, "notes/b.txt", "not a note")
    _put(folder, "data.json", "{}")
    _put(folder, ".tutor/state.json", "{}")
    _put(folder, ".trash/old.md", "# Old\n")
    _put(folder, ".obsidian/workspace.md", "# Workspace\n")
    (folder / "empty").mkdir()
    (folder / "sessions/nested").mkdir()

    tree = await library.tree()

    entries = {entry.path: entry for entry in tree.entries}
    assert set(entries) == {
        "sessions",
        "sessions/2026-12-01-1530.md",
        "sessions/nested",
        "exercises",
        EXERCISES,
        "guides",
        "guides/grammar",
        "guides/grammar/past.md",
        "progress.md",
        "notes",
        "notes/a.md",
        "empty",
    }
    assert {path for path, entry in entries.items() if entry.kind == "folder"} == {
        "sessions",
        "sessions/nested",
        "exercises",
        "guides",
        "guides/grammar",
        "notes",
        "empty",
    }
    assert {path: entry.protection for path, entry in entries.items()} == {
        "sessions": PROTECTED,
        "sessions/2026-12-01-1530.md": FREE,
        "sessions/nested": FREE,
        "exercises": PROTECTED,
        EXERCISES: Protection(rename=PROTECTED_REASON, delete=None),
        "guides": PROTECTED,
        "guides/grammar": FREE,
        "guides/grammar/past.md": FREE,
        "progress.md": PROTECTED,
        "notes": FREE,
        "notes/a.md": FREE,
        "empty": FREE,
    }


async def test_tree_gives_each_file_its_modification_time(
    library: LibraryService, folder: Path
) -> None:
    note = _put(folder, "notes/a.md", "# A\n", mtime_s=1_764_680_400)  # 2025-12-02 13:00 UTC

    [entry] = [entry for entry in (await library.tree()).entries if entry.path == "notes/a.md"]

    assert entry.modified is not None
    assert entry.modified.tzinfo is not None, "a time without offset is a guess in the browser"
    assert entry.modified == datetime.fromtimestamp(note.stat().st_mtime, UTC)


async def test_tree_of_a_folder_that_does_not_exist_yet_is_empty(
    library: LibraryService,
) -> None:
    assert (await library.tree()).entries == []


async def test_the_library_works_on_the_folder_in_use(
    library: LibraryService,
    repository: MemorySettings,
    worker: FakeWorker,
    folder: Path,
    tmp_path: Path,
) -> None:
    """The saved folder, else `VT_NOTES_DIR`: switching it in Settings switches the library,
    and the note-taker is handed the folder in use."""
    saved = tmp_path / "saved"
    _put(folder, "notes/environment.md", "# Environment\n")
    _put(saved, "notes/saved.md", "# Saved\n")
    text, records = _filled_exercises()
    _put(saved, EXERCISES, text)
    _write_state(saved, NotebookState(items=records))
    repository.saved = NotebookSettings(folder=str(saved))

    paths = {entry.path for entry in (await library.tree()).entries}
    await library.check(EXERCISES)

    assert "notes/saved.md" in paths
    assert "notes/environment.md" not in paths
    assert (await library.file("notes/saved.md")).title == "Saved"
    with pytest.raises(LibraryNotFoundError):
        await library.file("notes/environment.md")
    assert worker.checks == [(saved, PurePosixPath(EXERCISES))]


# ---------------------------------------------------------------- a file


async def test_file_view_of_a_pending_session_note(library: LibraryService, folder: Path) -> None:
    path = "sessions/2026-12-01-1530.md"
    note = _put(
        folder,
        path,
        _session("2026-12-01T15:30:12-03:00", ended="2026-12-01T15:52:40-03:00", notes="pending"),
    )

    view = await library.file(path)

    assert view == LibraryFile(
        path=path,
        text=note.read_text(encoding="utf-8"),
        version=_version(note),
        title="2026-12-01-1530",  # no title yet, no `# ` heading: the file name
        kind="session",
        properties={
            "type": "session",
            "started": "2026-12-01T15:30:12-03:00",
            "ended": "2026-12-01T15:52:40-03:00",
            "level": "B1",
            "notes": "pending",
            "notes_attempts": 0,
        },
        properties_error=None,
        items=[],
        checkable=0,
        checking=False,
        check_error=None,
        notes_pending=True,
        protection=FREE,
    )


async def test_file_view_of_a_completed_session_note(library: LibraryService, folder: Path) -> None:
    path = "sessions/2026-12-01-1530.md"
    _put(folder, path, _session("2026-12-01T15:30:12-03:00", title="Practising a job interview"))

    view = await library.file(path)

    assert (view.kind, view.title, view.notes_pending) == (
        "session",
        "Practising a job interview",
        False,
    )


async def test_file_properties_are_json_dates_become_iso_strings(
    library: LibraryService, folder: Path
) -> None:
    """Front matter written by hand: YAML reads dates and times as objects, which JSON cannot
    carry. They become ISO strings, nested ones too; everything else keeps its JSON type."""
    _put(
        folder,
        "notes/café.md",
        "---\n"
        "title: Café notes\n"
        "created: 2026-12-01\n"
        "started: 2026-12-01T15:30:12-03:00\n"
        "naive: 2026-11-29T10:00:00\n"
        "tags:\n- grammar\n- B1\n"
        "nested:\n  when: 2026-11-30\n  count: 3\n"
        "done: true\n"
        "score: 0.5\n"
        "empty:\n"
        "---\n"
        "# Heading\n\nBody.\n",
    )

    view = await library.file("notes/café.md")

    assert view.properties == {
        "title": "Café notes",
        "created": "2026-12-01",
        "started": "2026-12-01T15:30:12-03:00",
        "naive": "2026-11-29T10:00:00",
        "tags": ["grammar", "B1"],
        "nested": {"when": "2026-11-30", "count": 3},
        "done": True,
        "score": 0.5,
        "empty": None,
    }
    assert view.properties_error is None
    assert (view.title, view.kind) == ("Café notes", "note")
    LibraryFile.model_validate_json(view.model_dump_json())  # it travels as JSON


async def test_file_without_front_matter_has_no_properties(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "notes/plain.md", "# A plain note\n\nText.\n")

    view = await library.file("notes/plain.md")

    assert (view.properties, view.properties_error) == (None, None)
    assert (view.title, view.kind) == ("A plain note", "note")


async def test_file_with_broken_front_matter_says_why(
    library: LibraryService, folder: Path
) -> None:
    text = "---\ntitle: [unclosed\n---\n# Broken\n"
    _put(folder, "notes/broken.md", text)
    with pytest.raises(FrontMatterError) as broken:
        split_front_matter(text)

    view = await library.file("notes/broken.md")

    assert view.properties is None
    assert view.properties_error == str(broken.value)
    assert view.text == text


async def test_file_view_of_progress_is_protected(library: LibraryService, folder: Path) -> None:
    _put(folder, "progress.md", "---\ntype: progress\ngoals: []\n---\n")

    view = await library.file("progress.md")

    assert (view.kind, view.protection) == ("progress", PROTECTED)


async def test_file_view_of_an_exercise_file(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    """Its recorded items (only this file's), how many are filled and not judged yet (exact or
    not), and the worker's check status for it."""
    text, records = _filled_exercises()
    note = _put(folder, EXERCISES, text)
    other = ExerciseItemRecord(
        id="articles/1/1",
        path="exercises/articles.md",
        set=1,
        number=1,
        prompt="I saw ____ elephant.",
        answers=["an"],
    )
    _write_state(folder, NotebookState(items=[*records, other]))
    worker.errors[folder, PurePosixPath(EXERCISES)] = "The provider is down."

    view = await library.file(EXERCISES)

    assert view.kind == "exercises"
    assert view.title == "Irregular past simple"
    assert view.version == _version(note)
    assert view.items == [
        ExerciseItemView(id=record.id, set=1, number=record.number, verdict=record.verdict)
        for record in records
    ]
    assert view.checkable == 2  # item 1 (exact) and item 2 (for the model)
    assert (view.checking, view.check_error) == (False, "The provider is down.")
    assert view.protection == Protection(rename=PROTECTED_REASON, delete=None)
    assert view.notes_pending is False


async def test_file_view_shows_a_check_in_progress(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    text, records = _filled_exercises()
    _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=records))
    worker.checks.append((folder, PurePosixPath(EXERCISES)))

    assert (await library.file(EXERCISES)).checking is True


async def test_file_that_does_not_exist_is_not_found(library: LibraryService, folder: Path) -> None:
    _put(folder, "notes/a.md", "# A\n")

    with pytest.raises(LibraryNotFoundError) as missing:
        await library.file("notes/missing.md")

    assert missing.value.message


@pytest.mark.parametrize(
    "path",
    [".tutor/state.json", ".trash/notes/a.md", "notes/.hidden.md", "../outside.md", "/etc/x.md"],
)
async def test_file_never_reaches_hidden_or_outside_paths(
    library: LibraryService, folder: Path, path: str
) -> None:
    _write_state(folder, NotebookState())
    _put(folder, ".trash/notes/a.md", "# Trashed\n")
    _put(folder, "notes/.hidden.md", "# Hidden\n")

    with pytest.raises(LibraryPathError):
        await library.file(path)


# ---------------------------------------------------------------- writing


async def test_write_creates_a_note_only_when_absent(library: LibraryService, folder: Path) -> None:
    written = await library.write(FileWrite(path="notes/new.md", text="# New\n", version=None))

    note = folder / "notes/new.md"
    assert note.read_text(encoding="utf-8") == "# New\n"
    assert (written.path, written.text, written.title) == ("notes/new.md", "# New\n", "New")
    assert written.version == _version(note)


async def test_write_with_the_version_read_replaces_the_text(
    library: LibraryService, folder: Path
) -> None:
    note = _put(folder, "notes/a.md", "# A\n")
    read = await library.file("notes/a.md")

    written = await library.write(
        FileWrite(path="notes/a.md", text="# A\n\nMore.\n", version=read.version)
    )
    again = await library.write(
        FileWrite(path="notes/a.md", text="# A\n\nMore, again.\n", version=written.version)
    )

    assert note.read_text(encoding="utf-8") == "# A\n\nMore, again.\n"
    assert again.version == _version(note)
    assert (await library.file("notes/a.md")).text == "# A\n\nMore, again.\n"


async def test_write_over_a_newer_file_is_a_conflict(library: LibraryService, folder: Path) -> None:
    """The note-taker, a verdict or Obsidian wrote the file since the editor read it: nothing
    is written, and the conflict carries the file as it is now."""
    note = _put(folder, "notes/a.md", "# A\n")
    read = await library.file("notes/a.md")
    note.write_text("# A\n\nWritten in Obsidian meanwhile.\n", encoding="utf-8")

    with pytest.raises(LibraryConflictError) as conflict:
        await library.write(FileWrite(path="notes/a.md", text="# Mine\n", version=read.version))

    assert note.read_text(encoding="utf-8") == "# A\n\nWritten in Obsidian meanwhile.\n"
    current = conflict.value.current
    assert current is not None
    assert current.text == "# A\n\nWritten in Obsidian meanwhile.\n"
    assert current.version == _version(note)


async def test_creating_a_note_that_exists_is_a_conflict(
    library: LibraryService, folder: Path
) -> None:
    note = _put(folder, "notes/a.md", "# Already here\n")

    with pytest.raises(LibraryConflictError) as conflict:
        await library.write(FileWrite(path="notes/a.md", text="# New\n", version=None))

    assert note.read_text(encoding="utf-8") == "# Already here\n"
    assert conflict.value.current is not None
    assert conflict.value.current.text == "# Already here\n"


async def test_write_to_a_deleted_note_is_a_conflict_without_a_current_file(
    library: LibraryService, folder: Path
) -> None:
    note = _put(folder, "notes/a.md", "# A\n")
    read = await library.file("notes/a.md")
    note.unlink()

    with pytest.raises(LibraryConflictError) as conflict:
        await library.write(FileWrite(path="notes/a.md", text="# Mine\n", version=read.version))

    assert conflict.value.current is None
    assert not note.exists(), "a deleted note is only made again by `Save it again`"


@pytest.mark.parametrize(
    "path", ["notes/a.txt", "notes/a", ".tutor/state.md", "notes/.a.md", "../a.md", "/srv/a.md"]
)
async def test_write_only_reaches_markdown_notes_in_the_folder(
    library: LibraryService, folder: Path, path: str
) -> None:
    with pytest.raises(LibraryPathError):
        await library.write(FileWrite(path=path, text="x", version=None))

    assert not (folder / ".tutor").exists()
    assert not (folder.parent / "a.md").exists()


# ---------------------------------------------------------------- folders


async def test_make_folder(library: LibraryService, folder: Path) -> None:
    await library.make_folder("notes/Mis guías")

    assert (folder / "notes/Mis guías").is_dir()

    with pytest.raises(LibraryExistsError):
        await library.make_folder("notes/Mis guías")
    _put(folder, "notes/a.md", "# A\n")
    with pytest.raises(LibraryExistsError):
        await library.make_folder("notes/a.md")


@pytest.mark.parametrize("path", [".hidden", "notes/.git", "../outside", "/srv/x", "a//b"])
async def test_make_folder_refuses_hidden_and_outside_paths(
    library: LibraryService, folder: Path, tmp_path: Path, path: str
) -> None:
    with pytest.raises(LibraryPathError):
        await library.make_folder(path)

    assert not (tmp_path / "outside").exists()


# ---------------------------------------------------------------- renaming


async def test_move_renames_a_note_within_its_folder(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    _put(folder, "notes/a.md", "# A\n")

    moved = await library.move(MoveRequest(source="notes/a.md", target="notes/b.md"))

    assert moved == MoveResult(path="notes/b.md")
    assert not (folder / "notes/a.md").exists()
    assert (folder / "notes/b.md").read_text(encoding="utf-8") == "# A\n"
    assert worker.notes == []


async def test_move_rewrites_guide_records_so_the_agent_keeps_them(
    library: LibraryService, folder: Path
) -> None:
    """A renamed guide, or guide category folder, is still the agent's: its `created` records
    follow it, so the next reconciliation does not count it as deleted."""
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, "guides/grammar/articles.md", "# Articles\n")
    _put(folder, "guides/vocabulary/food.md", "# Food\n")
    _write_state(
        folder,
        NotebookState(
            created=[
                _created("guides/grammar/past.md", key="past"),
                _created("guides/grammar/articles.md", key="articles"),
                _created("guides/vocabulary/food.md", key="food"),
            ]
        ),
    )

    await library.move(
        MoveRequest(source="guides/grammar/past.md", target="guides/grammar/past simple.md")
    )
    await library.move(MoveRequest(source="guides/grammar", target="guides/gramática"))

    state = _read_state(folder)
    assert [record.path for record in state.created] == [
        "guides/gramática/past simple.md",
        "guides/gramática/articles.md",
        "guides/vocabulary/food.md",
    ]
    assert reconcile(state, await _existing(folder)).deleted == []


async def test_move_happens_under_the_state_lock(
    library: LibraryService, notebook: NotebookService, folder: Path
) -> None:
    """The rename and the record rewrite happen together under `state.json`'s lock: a
    reconciliation in between would see the guide gone and remember it as deleted."""
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _write_state(folder, NotebookState(created=[_created("guides/grammar/past.md")]))
    before = (folder / STATE).read_text(encoding="utf-8")

    async with notebook.state_lock:
        moving = asyncio.ensure_future(
            library.move(
                MoveRequest(source="guides/grammar/past.md", target="guides/grammar/simple.md")
            )
        )
        waited = await _waits_for_the_lock(moving)
        assert (folder / "guides/grammar/past.md").exists()
        assert (folder / STATE).read_text(encoding="utf-8") == before

    await moving
    assert waited, "the move did not wait for the state lock"
    assert [record.path for record in _read_state(folder).created] == ["guides/grammar/simple.md"]


async def test_moving_a_pending_session_note_queues_its_notes_again(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    _put(
        folder,
        "sessions/2026-12-01-1530.md",
        _session("2026-12-01T15:30:00-03:00", notes="pending"),
    )
    _put(folder, "sessions/2026-11-30-1000.md", _session("2026-11-30T10:00:00-03:00"))

    await library.move(
        MoveRequest(
            source="sessions/2026-12-01-1530.md", target="sessions/2026-12-01-1530 interview.md"
        )
    )
    await library.move(
        MoveRequest(source="sessions/2026-11-30-1000.md", target="sessions/2026-11-30 bakery.md")
    )

    assert worker.notes == [(folder, PurePosixPath("sessions/2026-12-01-1530 interview.md"))]


@pytest.mark.parametrize(
    ("source", "target"),
    [
        ("notes/a.md", "other/a.md"),
        ("notes/a.md", "a.md"),
        ("notes/a.md", "notes/sub/a.md"),
        ("guides/grammar", "notes/grammar"),
        ("sessions/2026-12-01-1530.md", "notes/2026-12-01-1530.md"),
    ],
)
async def test_move_keeps_an_entry_in_its_folder(
    library: LibraryService, folder: Path, source: str, target: str
) -> None:
    _put(folder, "notes/a.md", "# A\n")
    (folder / "notes/sub").mkdir()
    (folder / "other").mkdir()
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, "sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))

    with pytest.raises(LibraryPathError, match=RENAME_KEEPS_FOLDER):
        await library.move(MoveRequest(source=source, target=target))

    assert (folder / source).exists()
    assert not (folder / target).exists()


@pytest.mark.parametrize(
    ("source", "target"),
    [
        ("sessions", "conversations"),
        ("exercises", "practice"),
        ("guides", "reference"),
        ("progress.md", "goals.md"),
        (EXERCISES, "exercises/irregular verbs.md"),
    ],
)
async def test_move_refuses_the_note_takers_places(
    library: LibraryService, folder: Path, source: str, target: str
) -> None:
    _put(folder, "sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))
    _put(folder, EXERCISES, _exercises()[0])
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, "progress.md", "---\ntype: progress\n---\n")

    with pytest.raises(LibraryProtectedError) as refused:
        await library.move(MoveRequest(source=source, target=target))

    assert refused.value.message == PROTECTED_REASON
    assert (folder / source).exists()
    assert not (folder / target).exists()


async def test_move_of_a_missing_entry_is_not_found(library: LibraryService, folder: Path) -> None:
    (folder / "notes").mkdir(parents=True)

    with pytest.raises(LibraryNotFoundError):
        await library.move(MoveRequest(source="notes/missing.md", target="notes/b.md"))


async def test_move_onto_an_existing_entry_changes_nothing(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "notes/a.md", "# A\n")
    _put(folder, "notes/b.md", "# B\n")

    with pytest.raises(LibraryExistsError):
        await library.move(MoveRequest(source="notes/a.md", target="notes/b.md"))

    assert (folder / "notes/a.md").read_text(encoding="utf-8") == "# A\n"
    assert (folder / "notes/b.md").read_text(encoding="utf-8") == "# B\n"


@pytest.mark.parametrize(
    "target",
    [
        "notes/.hidden.md",
        "notes/b.txt",
        "notes/" + "x" * 118 + ".md",  # 121 characters
        "notes/a\\b.md",
        "../b.md",
    ],
    ids=["hidden", "not-markdown", "too-long", "backslash", "outside"],
)
async def test_move_refuses_a_target_name_a_note_cannot_have(
    library: LibraryService, folder: Path, target: str
) -> None:
    _put(folder, "notes/a.md", "# A\n")

    with pytest.raises(LibraryPathError):
        await library.move(MoveRequest(source="notes/a.md", target=target))

    assert (folder / "notes/a.md").exists()


# ---------------------------------------------------------------- deleting


async def test_delete_moves_a_note_to_the_trash(library: LibraryService, folder: Path) -> None:
    _put(folder, "notes/a.md", "# First\n")

    first = await library.delete("notes/a.md")
    _put(folder, "notes/a.md", "# Second\n")
    second = await library.delete("notes/a.md")

    assert first == TrashResult(trashed_to=".trash/notes/a.md")
    assert second == TrashResult(trashed_to=".trash/notes/a 2.md")
    assert not (folder / "notes/a.md").exists()
    assert (folder / ".trash/notes/a.md").read_text(encoding="utf-8") == "# First\n"
    assert (folder / ".trash/notes/a 2.md").read_text(encoding="utf-8") == "# Second\n"


async def test_delete_moves_a_folder_with_its_contents(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "notes/trip/day 1.md", "# Day 1\n")

    trashed = await library.delete("notes/trip")

    assert trashed == TrashResult(trashed_to=".trash/notes/trip")
    assert (folder / ".trash/notes/trip/day 1.md").read_text(encoding="utf-8") == "# Day 1\n"
    assert "notes/trip" not in {entry.path for entry in (await library.tree()).entries}


@pytest.mark.parametrize(
    ("path", "kind", "key"),
    [
        ("guides/grammar/past.md", "guide", "past"),
        (EXERCISES, "exercises", "past-simple-irregular"),
    ],
)
async def test_the_agent_never_makes_a_deleted_file_again(
    library: LibraryService, folder: Path, path: str, kind: MaterialKind, key: str
) -> None:
    """Deleting through the library is deleting by hand: the agent's reconciliation records
    the file as deleted (and drops its exercise items), so it is never made again."""
    text, records = _exercises()
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, EXERCISES, text)
    _write_state(
        folder,
        NotebookState(
            created=[
                _created("guides/grammar/past.md", key="past"),
                _created(EXERCISES, kind="exercises", key="past-simple-irregular"),
            ],
            items=records,
        ),
    )

    await library.delete(path)

    state = reconcile(_read_state(folder), await _existing(folder))
    assert [record.path for record in state.deleted] == [path]
    assert was_deleted(state, kind, key)
    if kind == "exercises":
        assert state.items == []


@pytest.mark.parametrize("path", ["sessions", "exercises", "guides", "progress.md"])
async def test_delete_refuses_the_note_takers_places(
    library: LibraryService, folder: Path, path: str
) -> None:
    _put(folder, "sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))
    _put(folder, EXERCISES, _exercises()[0])
    _put(folder, "guides/grammar/past.md", "# Past\n")
    _put(folder, "progress.md", "---\ntype: progress\n---\n")

    with pytest.raises(LibraryProtectedError) as refused:
        await library.delete(path)

    assert refused.value.message == PROTECTED_REASON
    assert (folder / path).exists()
    assert not (folder / ".trash").exists()


async def test_delete_of_a_missing_entry_is_not_found(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "notes/a.md", "# A\n")

    with pytest.raises(LibraryNotFoundError):
        await library.delete("notes/missing.md")


@pytest.mark.parametrize("path", [".tutor", ".tutor/state.json", ".trash/notes/a.md", "../x.md"])
async def test_delete_never_reaches_hidden_or_outside_paths(
    library: LibraryService, folder: Path, path: str
) -> None:
    _write_state(folder, NotebookState())
    _put(folder, ".trash/notes/a.md", "# Trashed\n")

    with pytest.raises(LibraryPathError):
        await library.delete(path)

    assert (folder / STATE).exists()
    assert (folder / ".trash/notes/a.md").exists()


# ---------------------------------------------------------------- search


async def test_search_finds_names_first_then_content(library: LibraryService, folder: Path) -> None:
    _put(
        folder,
        "notes/phrasal.md",
        "---\ntitle: Phrasal verbs\n---\n# Phrasal\n\nGet up early. Then get over it.\n",
    )
    _put(
        folder,
        "sessions/2026-12-01-1000.md",
        _session("2026-12-01T10:00:00-03:00", title="Get together"),
    )
    _put(folder, "notes/other.md", "# Other\n\nI need to get going.\n")
    _put(folder, "notes/unrelated.md", "# Unrelated\n\nNothing here.\n")
    _put(folder, "notes/get.txt", "get get get")
    _put(folder, "data.json", '{"get": 1}')
    _write_state(folder, NotebookState(agent_focus="get it right"))
    _put(folder, ".trash/get.md", "# Get\n\nget\n")
    _put(folder, ".obsidian/get.md", "# Get\n\nget\n")

    results = (await library.search("GET")).results

    assert [(result.path, result.name_match) for result in results[:1]] == [
        ("sessions/2026-12-01-1000.md", True)
    ]
    assert {result.path for result in results} == {
        "sessions/2026-12-01-1000.md",
        "notes/phrasal.md",
        "notes/other.md",
    }
    by_path = {result.path: result for result in results}
    phrasal = by_path["notes/phrasal.md"]
    assert (phrasal.title, phrasal.name_match) == ("Phrasal verbs", False)
    first = phrasal.snippets[0]
    assert isinstance(first, SearchSnippet)
    assert first.match == "Get"  # as the note wrote it
    assert first.after.startswith(" up early.")
    assert by_path["notes/other.md"].title == "Other"


async def test_search_ignores_accents_and_needs_two_characters(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "guides/Guía #2.md", "# Guía de verbos\n\nLa guía.\n")

    found = (await library.search("guia")).results
    short = (await library.search("g")).results

    assert [(result.path, result.title, result.name_match) for result in found] == [
        ("guides/Guía #2.md", "Guía de verbos", True)
    ]
    assert short == []


async def test_search_reads_the_new_text_of_a_changed_note(
    library: LibraryService, folder: Path
) -> None:
    note = _put(folder, "notes/a.md", "# A\n\nabout cats\n")
    assert [result.path for result in (await library.search("cats")).results] == ["notes/a.md"]

    note.write_text("# A\n\nabout dogs, a longer text now\n", encoding="utf-8")

    assert (await library.search("cats")).results == []
    assert [result.path for result in (await library.search("dogs")).results] == ["notes/a.md"]


def _found(results: list[SearchResult]) -> list[tuple[str, list[str]]]:
    """Each result's path, and what its snippets show as the match."""
    return [(result.path, [snippet.match for snippet in result.snippets]) for result in results]


async def test_search_never_shows_the_text_of_the_folder_it_left(
    library: LibraryService, repository: MemorySettings, tmp_path: Path
) -> None:
    """The folder is switched in Settings between two searches. Both folders hold the same
    note, path, size and modification time alike, with other words in it: each search finds
    the words of the folder in use, before and after switching back (as the read cache keeps
    texts, it keeps whatever it derives from them by folder too)."""
    one, two = tmp_path / "one", tmp_path / "two"
    _put(one, "notes/a.md", "# A\n\nabout cats\n", mtime_s=MTIME_S)
    _put(two, "notes/a.md", "# A\n\nabout dogs\n", mtime_s=MTIME_S)

    repository.saved = NotebookSettings(folder=str(one))
    in_one = (await library.search("cats")).results
    repository.saved = NotebookSettings(folder=str(two))
    cats_in_two = (await library.search("cats")).results
    dogs_in_two = (await library.search("dogs")).results
    repository.saved = NotebookSettings(folder=str(one))
    dogs_back_in_one = (await library.search("dogs")).results
    cats_back_in_one = (await library.search("cats")).results

    assert _found(in_one) == _found(cats_back_in_one) == [("notes/a.md", ["cats"])]
    assert _found(dogs_in_two) == [("notes/a.md", ["dogs"])]
    assert cats_in_two == dogs_back_in_one == []


async def test_search_of_a_note_restored_with_its_old_stamp_finds_its_new_text(
    library: LibraryService, folder: Path
) -> None:
    """A note is deleted, then a sync tool brings back a file of the same size with the old
    modification time, but another text: search finds the text that is there now (a file gone
    from a scan is forgotten, with all that was derived from it)."""
    note = _put(folder, "notes/a.md", "# A\n\nabout cats\n", mtime_s=MTIME_S)
    before = _found((await library.search("cats")).results)
    note.unlink()
    gone = (await library.search("cats")).results
    _put(folder, "notes/a.md", "# A\n\nabout dogs\n", mtime_s=MTIME_S)

    assert before == [("notes/a.md", ["cats"])]
    assert gone == []
    assert _found((await library.search("dogs")).results) == [("notes/a.md", ["dogs"])]
    assert (await library.search("cats")).results == []


async def _cpu_seconds[T](work: Awaitable[T]) -> tuple[T, float]:
    """`work`'s result, and the CPU time the whole process spent while it ran (worker threads
    included): unlike the clock on the wall, other programs on a busy machine do not count."""
    began = time.process_time()
    result = await work
    return result, time.process_time() - began


async def test_search_does_not_fold_unchanged_notes_again(
    library: LibraryService, folder: Path
) -> None:
    """Final review: every search folded every note again, character by character, although
    the read cache knew no note had changed (1 s per search for 365 notes). What is folded is
    kept by the note's stamp: once one search has folded a big library (24 notes of 50 KB of
    accented prose, none holding the word), the next search, for another word, costs under a
    third of that first one."""
    _put(folder, "notes/zygote.md", "# Zygote\n\nA zygote is a cell.\n")
    await library.search("zygote")  # the very first search's own costs are not the folding's
    body = PROSE * (BIG_NOTE_CHARS // len(PROSE))
    for number in range(BIG_NOTES):
        _put(folder, f"guides/long-{number:03}.md", f"# Long guide {number}\n\n{body}")

    first, folding = await _cpu_seconds(library.search("zygote"))
    next_one, folded = await _cpu_seconds(library.search("cell"))

    assert _found(first.results) == [("notes/zygote.md", ["Zygote"])]
    assert _found(next_one.results) == [("notes/zygote.md", ["cell"])]
    assert folded < folding / 3, (
        f"a search over notes already folded took {folded:.3f} s of CPU; "
        f"the one that folded them, {folding:.3f} s"
    )


# ---------------------------------------------------------------- the panel


def _seed_sessions(folder: Path) -> None:
    """Review Focus 4: hand-made and odd session notes, today being Wednesday 2026-12-02.

    | note     | started (own offset)       | ended                 | day (own) | minutes |
    |----------|----------------------------|-----------------------|-----------|---------|
    | s1       | 12-02 00:01 -03:00         | 00:31                 | 12-02 Wed | 30      |
    | s2       | 12-01 23:59 -03:00 (quoted)| 12-02 00:09           | 12-01 Tue | 10      |
    | s3 Tokyo | 11-30 07:00 +09:00         | (none)                | 11-30 Mon | 0       |
    | s4       | 11-29 10:00 (naive)        | 10:20 (naive)         | 11-29 Sun | -       |
    | s5       | 12-01 10:00 -03:00         | 09:00 (before start)  | 12-01 Tue | 0       |
    | s6       | 12-03 09:00 -03:00         | 09:15                 | tomorrow  | -       |
    | s7       | 11-27 18:00 -03:00         | 18:30                 | 11-27 Fri | -       |
    | s8       | 12-01 12:00 -03:00         | "later" (unreadable)  | 12-01 Tue | 0       |

    s3 is Monday by its own clock, but Sunday 19:00 in the api's offset: it keeps both the
    week and the streak (12-02, 12-01, 11-30, 11-29; 11-28 is missing). Broken notes (no
    `started`, front matter that does not parse) are skipped, never a 500.
    """
    irregular = ("past-simple-irregular", "Irregular past simple")
    articles = ("articles", "Articles")
    sessions = {
        "s1": _session(
            "2026-12-02T00:01:00-03:00",
            ended="2026-12-02T00:31:00-03:00",
            mistakes=(irregular, articles),
        ),
        "s2": _session(
            "'2026-12-01T23:59:00-03:00'",
            ended="'2026-12-02T00:09:00-03:00'",
            mistakes=(irregular, ("prepositions-of-time", "Prepositions of time")),
        ),
        "s3": _session("2026-11-30T07:00:00+09:00", mistakes=(irregular,)),
        "s4": _session(
            "2026-11-29T10:00:00",
            ended="2026-11-29T10:20:00",
            mistakes=(("third-person-s", "Third person -s"),),
        ),
        "s5": _session(
            "2026-12-01T10:00:00-03:00",
            ended="2026-12-01T09:00:00-03:00",
            mistakes=(articles, ("word-order", "Word order")),
        ),
        "s6": _session("2026-12-03T09:00:00-03:00", ended="2026-12-03T09:15:00-03:00"),
        "s7": _session(
            "2026-11-27T18:00:00-03:00",
            ended="2026-11-27T18:30:00-03:00",
            mistakes=(("false-friends", "False friends"),),
        ),
        "s8": _session("2026-12-01T12:00:00-03:00", ended="later"),
    }
    for name, text in sessions.items():
        _put(folder, f"sessions/{name}.md", text)
    _put(folder, "sessions/no-start.md", "---\ntype: session\nnotes: done\n---\n")
    _put(folder, "sessions/broken.md", "---\ntype: session\nstarted: [unclosed\n---\n")
    _put(folder, "sessions/not-a-session.md", "# Just a note in sessions\n")


async def test_dashboard_figures_on_odd_session_notes(
    library: LibraryService, folder: Path
) -> None:
    _seed_sessions(folder)

    dashboard = await library.dashboard()

    assert (dashboard.streak_days, dashboard.practised_today) == (4, True)
    assert (dashboard.week_sessions, dashboard.week_minutes) == (5, 40)


async def test_dashboard_streak_alive_from_yesterday(
    notebook: NotebookService, worker: FakeWorker, folder: Path
) -> None:
    _seed_sessions(folder)
    friday = datetime(2026, 12, 4, 9, 0, tzinfo=BUENOS_AIRES)
    library = LibraryService(
        notebook=notebook, worker=worker, cache=notebook.cache, now=lambda: friday
    )

    dashboard = await library.dashboard()

    # 12-03 (s6) is yesterday, 12-02 the day before: alive, not practised today.
    assert (dashboard.streak_days, dashboard.practised_today) == (5, False)


async def test_dashboard_mistakes_top_five_with_their_exercises(
    library: LibraryService, folder: Path
) -> None:
    _seed_sessions(folder)
    _put(folder, EXERCISES, _exercises()[0])

    mistakes = (await library.dashboard()).mistakes

    assert mistakes == [
        MistakeView(
            key="past-simple-irregular",
            label="Irregular past simple",
            sessions=3,
            exercises_path=EXERCISES,
        ),
        MistakeView(key="articles", label="Articles", sessions=2, exercises_path=None),
        MistakeView(key="false-friends", label="False friends", sessions=1, exercises_path=None),
        MistakeView(
            key="prepositions-of-time",
            label="Prepositions of time",
            sessions=1,
            exercises_path=None,
        ),
        MistakeView(key="third-person-s", label="Third person -s", sessions=1, exercises_path=None),
    ]


async def test_dashboard_exercises_count_items_of_files_that_exist(
    library: LibraryService, folder: Path
) -> None:
    text, records = _exercises()
    records[0] = records[0].model_copy(update={"verdict": "right"})
    records[1] = records[1].model_copy(update={"verdict": "wrong"})
    verdicts: list[Literal["right", "wrong"] | None] = ["right", "wrong", None]
    gone = [  # the learner deleted this file: its records no longer count
        ExerciseItemRecord(
            id=f"gone/1/{number}",
            path="exercises/gone.md",
            set=1,
            number=number,
            prompt="I ____ it.",
            answers=["did"],
            verdict=verdict,
        )
        for number, verdict in enumerate(verdicts, start=1)
    ]
    _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=[*records, *gone]))

    exercises = (await library.dashboard()).exercises

    assert exercises == ExerciseStats(judged=2, right=1, to_do=3)


async def test_dashboard_goals_are_the_first_five_active(
    library: LibraryService, folder: Path
) -> None:
    _put(
        folder,
        "progress.md",
        "---\n"
        "type: progress\n"
        "goals:\n"
        "- {id: g1, title: Hold a job interview, status: active}\n"
        "- {id: g2, title: Order at a restaurant, status: done}\n"
        "- Talk about my weekend\n"
        "- {id: g4, title: Goal four, status: active}\n"
        "- {id: g5, title: Goal five, status: active}\n"
        "- {id: g6, title: Goal six, status: active}\n"
        "- {id: g7, title: Goal seven, status: active}\n"
        "- {id: g8, title: Goal eight, status: dropped}\n"
        "---\n",
    )

    dashboard = await library.dashboard()

    assert dashboard.goals == [
        GoalView(id="g1", title="Hold a job interview"),
        GoalView(id=None, title="Talk about my weekend"),
        GoalView(id="g4", title="Goal four"),
        GoalView(id="g5", title="Goal five"),
        GoalView(id="g6", title="Goal six"),
    ]
    assert dashboard.goals_error is None


@pytest.mark.parametrize(
    "text",
    [
        "---\ngoals: [unclosed\n---\n",
        "---\ngoals: not a list\n---\n",
        "---\ntype: progress\ngoals: []\n",  # never closed
    ],
    ids=["yaml", "schema", "unclosed"],
)
async def test_dashboard_says_why_progress_cannot_be_read(
    library: LibraryService, folder: Path, text: str
) -> None:
    _seed_sessions(folder)
    _put(folder, "progress.md", text)
    with pytest.raises(BrokenProgressError) as broken:
        read_progress(text)

    dashboard = await library.dashboard()

    assert dashboard.goals == []
    assert dashboard.goals_error is not None
    assert broken.value.message in dashboard.goals_error
    assert dashboard.streak_days == 4  # the rest of the panel is still there


async def test_dashboard_recent_notes(library: LibraryService, folder: Path) -> None:
    """The 8 most recently modified notes, newest first, `progress.md` left out (it has its own
    place on the panel), with their kind and title. Only notes: no JSON, nothing hidden."""
    base = 1_764_680_400  # 2025-12-02 13:00 UTC; one second apart
    _put(folder, "notes/old-1.md", "# Old one\n", mtime_s=base + 1)
    _put(folder, "notes/old-2.md", "# Old two\n", mtime_s=base + 2)
    _put(
        folder,
        "guides/grammar/past.md",
        "---\ntype: guide\ntitle: Past simple guide\n---\n# Past\n",
        mtime_s=base + 3,
    )
    _put(folder, "exercises/articles.md", "# Articles\n", mtime_s=base + 4)
    _put(
        folder,
        "sessions/2026-12-01-1000.md",
        _session("2026-12-01T10:00:00-03:00", title="At the bakery"),
        mtime_s=base + 5,
    )
    _put(folder, "notes/plain.md", "No heading here.\n", mtime_s=base + 6)
    _put(folder, "notes/heading.md", "# A heading\n", mtime_s=base + 7)
    _put(folder, "notes/front.md", "---\ntitle: Front title\n---\n# Not this\n", mtime_s=base + 8)
    _put(folder, "notes/nine.md", "# Nine\n", mtime_s=base + 9)
    _put(folder, "notes/ten.md", "# Ten\n", mtime_s=base + 10)
    _put(folder, "progress.md", "---\ntype: progress\n---\n", mtime_s=base + 11)
    _put(folder, "data.json", "{}", mtime_s=base + 12)
    _put(folder, ".tutor/state.json", dump_state(NotebookState()), mtime_s=base + 13)
    _put(folder, ".trash/notes/gone.md", "# Gone\n", mtime_s=base + 14)

    recent = (await library.dashboard()).recent

    assert [(note.path, note.kind, note.title) for note in recent] == [
        ("notes/ten.md", "note", "Ten"),
        ("notes/nine.md", "note", "Nine"),
        ("notes/front.md", "note", "Front title"),
        ("notes/heading.md", "note", "A heading"),
        ("notes/plain.md", "note", "plain"),
        ("sessions/2026-12-01-1000.md", "session", "At the bakery"),
        ("exercises/articles.md", "exercises", "Articles"),
        ("guides/grammar/past.md", "guide", "Past simple guide"),
    ]
    assert recent[0].modified == datetime.fromtimestamp(base + 10, UTC)
    assert recent[0].modified.tzinfo is not None


async def test_dashboard_of_a_folder_that_does_not_exist_yet(
    library: LibraryService,
) -> None:
    assert await library.dashboard() == Dashboard(
        streak_days=0,
        practised_today=False,
        week_sessions=0,
        week_minutes=0,
        exercises=ExerciseStats(judged=0, right=0, to_do=0),
        goals=[],
        goals_error=None,
        mistakes=[],
        recent=[],
    )


# ---------------------------------------------------------------- checking answers


async def test_check_grades_exact_answers_now_and_queues_the_rest(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    text, records = _filled_exercises()
    note = _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=records))

    view = await library.check(EXERCISES)

    written = note.read_text(encoding="utf-8")
    assert "1. Yesterday I Went to the cinema.\n   ✓\n" in written
    assert "2. She maked a cake last week.\n   > [!success]- Solution" in written  # for the model
    assert written.count("✓") == 2  # item 1 now, item 4 as it was: never twice
    items = {item.id: item.verdict for item in _read_state(folder).items}
    assert items == {
        "past-simple-irregular/1/1": "right",
        "past-simple-irregular/1/2": None,
        "past-simple-irregular/1/3": None,
        "past-simple-irregular/1/4": None,
        "past-simple-irregular/1/5": "right",
    }
    assert worker.checks == [(folder, PurePosixPath(EXERCISES))]
    assert view.path == EXERCISES
    assert view.text == written
    assert view.version == _version(note)
    assert view.checkable == 1
    assert view.checking is True
    assert [item.verdict for item in view.items] == ["right", None, None, None, "right"]


async def test_check_with_only_exact_answers_queues_nothing(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    text, records = _exercises()
    text = text.replace("1. Yesterday I ____ to the cinema.", "1. Yesterday I WENT to the cinema.")
    text = text.replace("3. We ____ the film twice.", "3. We  saw  the film twice.")
    _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=records))

    view = await library.check(EXERCISES)

    assert worker.checks == []
    assert (view.checkable, view.checking) == (0, False)
    assert [item.verdict for item in view.items] == ["right", None, "right", None, None]


async def test_check_with_nothing_filled_writes_nothing(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    text, records = _exercises()
    note = _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=records))
    version = _version(note)

    view = await library.check(EXERCISES)

    assert note.read_text(encoding="utf-8") == text
    assert view.version == version
    assert worker.checks == []


async def test_check_waits_for_the_state_lock(
    library: LibraryService, notebook: NotebookService, folder: Path
) -> None:
    """Verdicts and `state.json` change together, under the lock the note-taker shares."""
    text, records = _filled_exercises()
    note = _put(folder, EXERCISES, text)
    _write_state(folder, NotebookState(items=records))

    async with notebook.state_lock:
        checking = asyncio.ensure_future(library.check(EXERCISES))
        waited = await _waits_for_the_lock(checking)
        assert note.read_text(encoding="utf-8") == text

    await checking
    assert waited, "the check did not wait for the state lock"
    assert "   ✓\n" in note.read_text(encoding="utf-8").split("2. She maked")[0]


async def test_check_of_a_missing_file_is_not_found(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    _write_state(folder, NotebookState(items=_exercises()[1]))

    with pytest.raises(LibraryNotFoundError):
        await library.check(EXERCISES)

    assert worker.checks == []


async def test_check_never_reaches_hidden_paths(library: LibraryService, folder: Path) -> None:
    _write_state(folder, NotebookState())

    with pytest.raises(LibraryPathError):
        await library.check(".tutor/state.json")


# ---------------------------------------------------------------- the default clock


async def test_without_a_clock_the_panel_uses_the_api_local_time(
    notebook: NotebookService, worker: FakeWorker, folder: Path
) -> None:
    started = datetime.now().astimezone().replace(microsecond=0)
    _put(folder, "sessions/now.md", _session(started.isoformat()))
    library = LibraryService(notebook=notebook, worker=worker, cache=notebook.cache)

    dashboard = await library.dashboard()

    assert (dashboard.streak_days, dashboard.practised_today) == (1, True)


# ---------------------------------------------------------------- audit: odd front matter


async def test_file_properties_of_odd_yaml_travel_as_json(
    library: LibraryService, folder: Path
) -> None:
    """YAML tags Obsidian never writes but a hand or a script can: bytes, sets, ordered maps
    (tuples), mappings keyed by dates, numbers or null. Each becomes something JSON carries."""
    _put(
        folder,
        "notes/odd.md",
        "---\n"
        "title: Odd YAML\n"
        "blob: !!binary aGVsbG8=\n"
        "tags: !!set {grammar: null, B1: null}\n"
        "ordered: !!omap [{first: 1}, {second: 2}]\n"
        "pairs: !!pairs [{x: 1}, {x: 2}]\n"
        "keys: {2026-12-01: a date, 1: a number, null: nothing}\n"
        "deep: [[2026-11-30, {when: 2026-11-29 10:00:00}]]\n"
        "big: 123456789012345678901234567890\n"
        "---\n"
        "Body.\n",
    )

    view = await library.file("notes/odd.md")

    properties = view.properties
    assert properties is not None
    assert view.properties_error is None
    json.dumps(properties, allow_nan=False)  # strict JSON, nothing Python-only left
    assert properties["title"] == "Odd YAML"
    assert isinstance(properties["blob"], str)
    assert isinstance(properties["tags"], str)
    assert properties["ordered"] == [["first", 1], ["second", 2]]
    assert properties["pairs"] == [["x", 1], ["x", 2]]
    keys = properties["keys"]
    assert isinstance(keys, dict)
    assert keys["2026-12-01"] == "a date"
    assert keys["1"] == "a number"
    assert "nothing" in keys.values()
    assert properties["deep"] == [["2026-11-30", {"when": "2026-11-29T10:00:00"}]]
    assert properties["big"] == 123456789012345678901234567890
    assert LibraryFile.model_validate_json(view.model_dump_json()) == view


@pytest.mark.parametrize(
    "front",
    ["looped: &x [1, *x]\n", "looped: &x {self: *x}\n"],
    ids=["list", "mapping"],
)
async def test_file_with_front_matter_that_refers_to_itself_still_opens(
    library: LibraryService, folder: Path, front: str
) -> None:
    """A YAML alias inside its own anchor builds a value that contains itself: the note still
    opens (its text, at least), and whatever `properties` holds is finite JSON."""
    text = f"---\ntitle: Loop\n{front}---\n# Loop\n"
    _put(folder, "notes/loop.md", text)

    view = await library.file("notes/loop.md")

    assert view.text == text
    json.dumps(view.properties, allow_nan=False)
    LibraryFile.model_validate_json(view.model_dump_json())


# ---------------------------------------------------------------- audit: versions


@pytest.mark.parametrize(
    "version",
    ["", "garbage", "12", "-", "1-2-3", "abc-12", "12-abc", "9" * 5000 + "-1"],
    ids=["empty", "word", "no-dash", "dash", "three-parts", "bad-mtime", "bad-size", "huge"],
)
async def test_write_with_a_version_no_file_can_have_is_a_conflict(
    library: LibraryService, folder: Path, version: str
) -> None:
    """A version is opaque to the UI, but one the api cannot have built matches no file: never
    a 500, never a write; the conflict carries the note as it is."""
    note = _put(folder, "notes/a.md", "# A\n")

    with pytest.raises(LibraryConflictError) as conflict:
        await library.write(FileWrite(path="notes/a.md", text="# Mine\n", version=version))

    assert note.read_text(encoding="utf-8") == "# A\n"
    assert conflict.value.current is not None
    assert conflict.value.current.text == "# A\n"


async def test_write_with_a_version_no_file_can_have_never_creates_the_note(
    library: LibraryService, folder: Path
) -> None:
    (folder / "notes").mkdir(parents=True)

    with pytest.raises(LibraryConflictError) as conflict:
        await library.write(FileWrite(path="notes/new.md", text="# New\n", version="garbage"))

    assert conflict.value.current is None
    assert not (folder / "notes/new.md").exists()


async def test_write_keeps_a_long_name_the_learner_gave_the_file_by_hand(
    library: LibraryService, folder: Path
) -> None:
    """Names longer than 120 characters are refused only as new names: a note named that way
    outside the app can still be edited."""
    path = "notes/" + "n" * 150 + ".md"
    note = _put(folder, path, "# Long\n")

    written = await library.write(
        FileWrite(path=path, text="# Long\n\nMore.\n", version=_version(note))
    )

    assert written.text == note.read_text(encoding="utf-8") == "# Long\n\nMore.\n"


# ---------------------------------------------------------------- audit: new names


async def test_make_folder_refuses_a_name_longer_than_120_characters(
    library: LibraryService, folder: Path
) -> None:
    """Global Constraints: "A new name has at most 120 characters. Violations answer 422"."""
    (folder / "notes").mkdir(parents=True)

    with pytest.raises(LibraryPathError):
        await library.make_folder("notes/" + "f" * 121)

    assert list((folder / "notes").iterdir()) == []
    await library.make_folder("notes/" + "f" * 120)  # the longest new name
    assert (folder / "notes" / ("f" * 120)).is_dir()


async def test_creating_a_note_refuses_a_name_longer_than_120_characters(
    library: LibraryService, folder: Path
) -> None:
    """Global Constraints: created files are new names, at most 120 characters with `.md`."""
    (folder / "notes").mkdir(parents=True)

    with pytest.raises(LibraryPathError):
        await library.write(
            FileWrite(path="notes/" + "n" * 118 + ".md", text="# Long\n", version=None)
        )

    assert list((folder / "notes").iterdir()) == []
    await library.write(FileWrite(path="notes/" + "n" * 117 + ".md", text="# Ok\n", version=None))


# ---------------------------------------------------------------- audit: renaming


@pytest.mark.parametrize("path", ["notes/a.md", "notes/trip"], ids=["note", "folder"])
async def test_renaming_to_the_same_name_is_already_there(
    library: LibraryService, folder: Path, path: str
) -> None:
    _put(folder, "notes/a.md", "# A\n")
    _put(folder, "notes/trip/day 1.md", "# Day 1\n")

    with pytest.raises(LibraryExistsError):
        await library.move(MoveRequest(source=path, target=path))

    assert (folder / "notes/a.md").read_text(encoding="utf-8") == "# A\n"
    assert (folder / "notes/trip/day 1.md").read_text(encoding="utf-8") == "# Day 1\n"


@pytest.mark.parametrize("notes", ["pending", "done"])
@pytest.mark.parametrize(
    "target",
    ["sessions/2026-12-01-1530", "sessions/2026-12-01-1530.txt", "sessions/2026-12-01-1530.MD"],
    ids=["no-suffix", "txt", "capital-md"],
)
async def test_a_session_note_keeps_a_markdown_name(
    library: LibraryService, worker: FakeWorker, folder: Path, target: str, notes: str
) -> None:
    """A renamed note must stay a note: the tree, search and the note-taker only see `.md`."""
    source = "sessions/2026-12-01-1530.md"
    _put(folder, source, _session("2026-12-01T15:30:00-03:00", notes=notes))

    with pytest.raises(LibraryPathError):
        await library.move(MoveRequest(source=source, target=target))

    assert (folder / source).exists()
    assert not (folder / target).exists()
    assert worker.notes == []


async def test_renaming_guides_leaves_a_broken_state_json_alone(
    library: LibraryService, folder: Path
) -> None:
    """With `state.json` unreadable there are no records to follow the guide; the file the
    note-taker reports and rebuilds is not replaced by an empty one."""
    _put(folder, "guides/grammar/past.md", "# Past\n")
    broken = _put(folder, str(STATE), '{"created": [')

    await library.move(MoveRequest(source="guides/grammar/past.md", target="guides/grammar/b.md"))
    await library.move(MoveRequest(source="guides/grammar", target="guides/gramática"))

    assert broken.read_text(encoding="utf-8") == '{"created": ['
    assert (folder / "guides/gramática/b.md").read_text(encoding="utf-8") == "# Past\n"


async def test_renaming_the_learners_own_notes_leaves_state_json_alone(
    library: LibraryService, folder: Path
) -> None:
    """Nothing the agent recorded moved: `state.json` keeps its bytes and its stamp, and a
    folder that never had one does not get one."""
    _put(folder, "notes/a.md", "# A\n")
    await library.move(MoveRequest(source="notes/a.md", target="notes/b.md"))
    assert not (folder / ".tutor").exists()

    _write_state(folder, NotebookState(created=[_created("guides/grammar/past.md")]))
    state = folder / STATE
    before = (state.read_bytes(), state.stat().st_mtime_ns)
    await library.move(MoveRequest(source="notes/b.md", target="notes/c.md"))

    assert (state.read_bytes(), state.stat().st_mtime_ns) == before


@pytest.mark.parametrize(
    ("source", "target"),
    [
        ("notes/sessions", "notes/conversations"),
        ("notes/exercises", "notes/practice"),
        ("notes/guides", "notes/reference"),
        ("notes/progress.md", "notes/goals.md"),
        ("guides/sessions", "guides/talks"),
        ("sessions/nested", "sessions/older"),
        ("exercises/extra", "exercises/more"),
    ],
)
async def test_names_like_the_note_takers_places_elsewhere_are_free(
    library: LibraryService, folder: Path, source: str, target: str
) -> None:
    """Only the top-level `sessions/`, `exercises/`, `guides/` and `progress.md` (and files
    directly in `exercises/`) are the note-taker's: the same names deeper down are the
    learner's to rename and delete."""
    if source.endswith(".md"):
        _put(folder, source, "# Mine\n")
    else:
        _put(folder, f"{source}/inside.md", "# Mine\n")

    moved = await library.move(MoveRequest(source=source, target=target))
    trashed = await library.delete(target)

    assert moved == MoveResult(path=target)
    assert trashed == TrashResult(trashed_to=f".trash/{target}")
    assert not (folder / source).exists()
    assert not (folder / target).exists()


async def test_deleting_a_folder_that_holds_names_like_the_note_takers_places(
    library: LibraryService, folder: Path
) -> None:
    _put(folder, "notes/sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))
    _put(folder, "notes/exercises/past.md", "# Past\n")
    _put(folder, "notes/progress.md", "# Progress\n")
    _put(folder, "sessions/2026-12-01-1530.md", _session("2026-12-01T15:30:00-03:00"))

    trashed = await library.delete("notes")

    assert trashed == TrashResult(trashed_to=".trash/notes")
    assert (folder / ".trash/notes/sessions/2026-12-01-1530.md").exists()
    assert (folder / ".trash/notes/progress.md").exists()
    assert (folder / "sessions/2026-12-01-1530.md").exists()


# ---------------------------------------------------------------- audit: a broken state.json

BROKEN_STATE = '{"created": ['
"""`state.json` cut short (a sync tool, an editor): not JSON, so the agent's records are lost
until the note-taker rebuilds it."""


async def test_file_view_with_a_broken_state_json_has_no_items(
    library: LibraryService, folder: Path
) -> None:
    text, _ = _filled_exercises()
    _put(folder, EXERCISES, text)
    _put(folder, str(STATE), BROKEN_STATE)

    view = await library.file(EXERCISES)

    assert (view.items, view.checkable) == ([], 0)
    assert view.text == text


async def test_check_with_a_broken_state_json_writes_nothing(
    library: LibraryService, worker: FakeWorker, folder: Path
) -> None:
    """Only recorded items can be checked, and a broken `state.json` holds no records: the file
    keeps its text, `state.json` keeps its bytes (the note-taker reports and rebuilds it), and
    nothing goes to the model."""
    text, _ = _filled_exercises()
    note = _put(folder, EXERCISES, text)
    state = _put(folder, str(STATE), BROKEN_STATE)

    view = await library.check(EXERCISES)

    assert note.read_text(encoding="utf-8") == text
    assert state.read_text(encoding="utf-8") == BROKEN_STATE
    assert worker.checks == []
    assert (view.items, view.checkable, view.checking) == ([], 0, False)


async def test_dashboard_with_a_broken_state_json(library: LibraryService, folder: Path) -> None:
    """No exercise figures can be read, the rest of the panel is still there, and the panel
    never writes."""
    _seed_sessions(folder)
    text, _ = _filled_exercises()
    _put(folder, EXERCISES, text)
    state = _put(folder, str(STATE), BROKEN_STATE)

    dashboard = await library.dashboard()

    assert dashboard.exercises == ExerciseStats(judged=0, right=0, to_do=0)
    assert (dashboard.streak_days, dashboard.week_sessions) == (4, 5)
    assert state.read_text(encoding="utf-8") == BROKEN_STATE


@pytest.mark.parametrize(
    "text", ["[]", '{"created": "not a list"}', ""], ids=["list", "schema", "empty"]
)
async def test_a_state_json_that_does_not_fit_its_schema_is_broken_too(
    library: LibraryService, worker: FakeWorker, folder: Path, text: str
) -> None:
    exercises, _ = _filled_exercises()
    _put(folder, EXERCISES, exercises)
    state = _put(folder, str(STATE), text)

    view = await library.check(EXERCISES)
    dashboard = await library.dashboard()

    assert (view.items, worker.checks) == ([], [])
    assert dashboard.exercises == ExerciseStats(judged=0, right=0, to_do=0)
    assert state.read_text(encoding="utf-8") == text


# ---------------------------------------------------------------- audit: odd timestamps


async def test_a_note_dated_past_year_9999_does_not_break_the_tree_or_the_panel(
    library: LibraryService, folder: Path
) -> None:
    """A broken clock or sync tool can stamp a file far in the future (the disk takes it).
    The tree and the panel still answer, and list the note."""
    _put(folder, "notes/a.md", "# A\n")
    future = _put(folder, "notes/future.md", "# Future\n")
    year_10000 = 253_402_300_800 + 100
    os.utime(future, ns=(year_10000 * 1_000_000_000, year_10000 * 1_000_000_000))
    if future.stat().st_mtime_ns // 1_000_000_000 != year_10000:  # pragma: no cover
        pytest.skip("this file system cannot keep such a time")

    tree = await library.tree()
    dashboard = await library.dashboard()

    assert {"notes/a.md", "notes/future.md"} <= {entry.path for entry in tree.entries}
    assert "notes/a.md" in {note.path for note in dashboard.recent}
