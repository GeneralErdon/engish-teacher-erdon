"""The library: the learning folder as the app shows it. Its tree, its notes (written only over
the version they were based on), renames and the trash, search, the progress panel's figures
and checking the exercises the learner filled in.

Everything works on the folder in use (the notebook service's) through the shared read cache.
The note-taker's records in `state.json` change only under the lock the notebook service and
the worker share, so a rename never makes the agent think a file was deleted.
"""

import asyncio
import logging
import math
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from datetime import UTC, date, datetime
from functools import partial
from pathlib import Path, PurePosixPath
from typing import Literal, Protocol

import anyio
from pydantic import JsonValue

from vt_api.domain.library.dashboard import exercise_stats, streak, week_figures
from vt_api.domain.library.notes import note_kind, note_title, version_of
from vt_api.domain.library.paths import NAME_MAX, LibraryPathError, library_path, protection
from vt_api.domain.library.records import moved
from vt_api.domain.library.search import Hit, fold, search
from vt_api.domain.notebook.exercises import filled_items
from vt_api.domain.notebook.frontmatter import FrontMatterError, split_front_matter
from vt_api.domain.notebook.mistakes import key_counts
from vt_api.domain.notebook.paths import PROGRESS_FILE, SESSIONS_DIR, STATE_FILE, exercises_path
from vt_api.domain.notebook.progress import BrokenProgressError, read_progress
from vt_api.domain.notebook.session import read_session_meta
from vt_api.domain.notebook.state import dump_state
from vt_api.ports.notebook import (
    FOLDER_ROOT,
    Entry,
    EntryExistsError,
    EntryMissingError,
    FileText,
    FolderStore,
    Stamp,
)
from vt_api.services.exercise_checks import filled, with_verdicts, write_verdicts_guarded
from vt_api.services.folder_cache import FolderCache, SearchView
from vt_api.services.notebook import NotebookService, read_state
from vt_contracts.library import (
    Dashboard,
    ExerciseItemView,
    ExerciseStats,
    FileWrite,
    GoalView,
    LibraryFile,
    LibraryTree,
    MistakeView,
    MoveRequest,
    MoveResult,
    Protection,
    RecentNote,
    SearchResult,
    SearchResults,
    SearchSnippet,
    TrashResult,
    TreeEntry,
)

logger = logging.getLogger(__name__)

NOTE_SUFFIX = ".md"
GOALS_SHOWN = 5
MISTAKES_SHOWN = 5
RECENT_SHOWN = 8
SAME_FOLDER = "Rename keeps an entry in its folder."


def _local_now() -> datetime:
    return datetime.now().astimezone()


class LibraryNotFoundError(LookupError):
    """No such note or folder. → 404"""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


class LibraryExistsError(Exception):
    """Something is already where an entry would go. → 409"""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


class LibraryProtectedError(Exception):
    """The note-taker keeps this entry where it is. → 409"""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


class LibraryConflictError(Exception):
    """The note changed since the version a write was based on (or is gone). → 409, with the
    note as it is now."""

    def __init__(self, current: LibraryFile | None) -> None:
        super().__init__("The note changed since it was read.")
        self.current = current


class LibraryWorker(Protocol):
    """What the library needs from the note-taking worker."""

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None: ...

    def enqueue_check(self, root: Path, path: PurePosixPath) -> None: ...

    def checking(self, root: Path) -> frozenset[PurePosixPath]: ...

    def check_error(self, root: Path, path: PurePosixPath) -> str | None: ...


@dataclass(frozen=True, slots=True)
class _Parsed:
    properties: dict[str, object] | None
    error: str | None
    body: str


def _parse(text: str) -> _Parsed:
    try:
        meta, body = split_front_matter(text)
    except FrontMatterError as error:
        return _Parsed(properties=None, error=str(error), body=text)
    has_front_matter = body != text
    return _Parsed(properties=meta if has_front_matter else None, error=None, body=body)


PROPERTY_VALUES_MAX = 10_000
"""Values the front matter may show: YAML aliases can repeat a list without end (one that holds
itself, or the few hundred bytes of a "billion laughs")."""


def _json(value: object) -> JsonValue:
    """Front matter as strict JSON: dates and times become ISO text, a number JSON cannot hold
    (NaN, infinity) becomes null, anything else odd becomes text. A value that holds itself, and
    anything past `PROPERTY_VALUES_MAX` values, is left out as null."""
    left = [PROPERTY_VALUES_MAX]

    def convert(item: object, holding: frozenset[int]) -> JsonValue:
        left[0] -= 1
        if left[0] < 0 or id(item) in holding:
            return None
        if item is None or isinstance(item, bool | int | str):
            return item
        if isinstance(item, float):
            return item if math.isfinite(item) else None
        if isinstance(item, datetime | date):
            return item.isoformat()
        if isinstance(item, Mapping):
            inside = holding | {id(item)}
            return {str(key): convert(inner, inside) for key, inner in item.items()}
        if isinstance(item, list | tuple):
            inside = holding | {id(item)}
            return [convert(inner, inside) for inner in item]
        return str(item)

    return convert(value, frozenset())


def _when(stamp: Stamp) -> datetime | None:
    """A stamp's modification time, as `os.stat`'s float seconds would give it; `None` for one
    a date cannot hold (a file dated past the year 9999)."""
    seconds = stamp.mtime_ns // 1_000_000_000 + (stamp.mtime_ns % 1_000_000_000) * 1e-9
    try:
        return datetime.fromtimestamp(seconds, UTC)
    except ValueError, OverflowError, OSError:
        return None


def _stamp_of(version: str | None) -> Stamp | None:
    """The stamp a version was built from; one that cannot be read matches no file."""
    if version is None:
        return None
    mtime, _, size = version.partition("-")
    try:
        return Stamp(mtime_ns=int(mtime), size=int(size))
    except ValueError:
        return Stamp(mtime_ns=-1, size=-1)


def _check_new_name(path: PurePosixPath) -> None:
    """A name the learner gives now (a new note or folder, a rename) is at most `NAME_MAX`
    characters; names already on disk are left as they are."""
    if len(path.name) > NAME_MAX:
        msg = f"The name is longer than {NAME_MAX} characters."
        raise LibraryPathError(msg)


def _is_note(entry: Entry) -> bool:
    return entry.kind == "file" and entry.path.suffix == NOTE_SUFFIX


def _protection(path: PurePosixPath, kind: Literal["file", "folder"]) -> Protection:
    rename, delete = protection(path, kind)
    return Protection(rename=rename, delete=delete)


def _search_notes(
    query: str,
    notes: list[tuple[PurePosixPath, str, Stamp]],
    known: Mapping[PurePosixPath, SearchView],
) -> tuple[list[Hit], dict[PurePosixPath, SearchView]]:
    """The search over `notes`, run in a worker thread: each note's title and folded text come
    from `known` when its version was seen before, else they are made now and returned as
    `fresh` for the cache. Only notes whose folded text holds the query are read character by
    character."""
    fresh: dict[PurePosixPath, SearchView] = {}
    rows: list[tuple[str, str, str]] = []
    folded: dict[str, str] = {}
    for path, text, stamp in notes:
        view = known.get(path)
        if view is None:
            parsed = _parse(text)
            view = SearchView(
                stamp=stamp,
                title=note_title(path, parsed.properties, parsed.body),
                folded=fold(text),
            )
            fresh[path] = view
        rows.append((str(path), view.title, text))
        folded[str(path)] = view.folded
    return search(query, rows, folded=folded), fresh


class LibraryService:
    def __init__(
        self,
        *,
        notebook: NotebookService,
        worker: LibraryWorker,
        cache: FolderCache,
        now: Callable[[], datetime] = _local_now,
    ) -> None:
        self._notebook = notebook
        self._worker = worker
        self._cache = cache
        self._now = now

    @property
    def _state_lock(self) -> asyncio.Lock:
        return self._notebook.state_lock

    # ------------------------------------------------------------ reading

    async def tree(self) -> LibraryTree:
        store = await self._notebook.store()
        entries = [
            TreeEntry(
                path=str(entry.path),
                kind=entry.kind,
                modified=_when(entry.stamp),
                protection=_protection(entry.path, entry.kind),
            )
            for entry in await self._cache.entries(store)
            if entry.kind == "folder" or _is_note(entry)
        ]
        return LibraryTree(entries=entries)

    async def file(self, path: str) -> LibraryFile:
        note = library_path(path, note=True)
        store = await self._notebook.store()
        read = await store.read(note)
        if read is None:
            msg = f"{note} does not exist."
            raise LibraryNotFoundError(msg)
        return await self._view(store, note, read)

    async def _view(self, store: FolderStore, path: PurePosixPath, read: FileText) -> LibraryFile:
        parsed = _parse(read.text)
        kind = note_kind(path, parsed.properties)
        state, _ = await read_state(store)
        records = [item for item in state.items if item.path == str(path)]
        waiting = [item for item in records if item.verdict is None]
        meta = read_session_meta(path, read.text) if kind == "session" else None
        return LibraryFile(
            path=str(path),
            text=read.text,
            version=version_of(read.stamp.mtime_ns, read.stamp.size),
            title=note_title(path, parsed.properties, parsed.body),
            kind=kind,
            properties=(
                {key: _json(value) for key, value in parsed.properties.items()}
                if parsed.properties is not None
                else None
            ),
            properties_error=parsed.error,
            items=[
                ExerciseItemView(id=item.id, set=item.set, number=item.number, verdict=item.verdict)
                for item in records
            ],
            checkable=len(filled_items(read.text, waiting)),
            checking=path in self._worker.checking(store.root),
            check_error=self._worker.check_error(store.root, path),
            notes_pending=meta is not None and meta.notes == "pending",
            protection=_protection(path, "file"),
        )

    async def _current(self, store: FolderStore, path: PurePosixPath) -> LibraryFile | None:
        read = await store.read(path)
        return await self._view(store, path, read) if read is not None else None

    # ------------------------------------------------------------ writing

    async def write(self, body: FileWrite) -> LibraryFile:
        """Write the note only over the version it was based on (`None`: only if absent)."""
        note = library_path(body.path, note=True)
        if body.version is None:
            _check_new_name(note)
        store = await self._notebook.store()
        if not await store.write_if_unchanged(note, body.text, _stamp_of(body.version)):
            raise LibraryConflictError(await self._current(store, note))
        current = await self._current(store, note)
        if current is None:  # pragma: no cover (deleted in the instant after the write)
            raise LibraryConflictError(None)
        return current

    async def make_folder(self, path: str) -> None:
        folder = library_path(path)
        _check_new_name(folder)
        store = await self._notebook.store()
        try:
            await store.make_folder(folder)
        except EntryExistsError as error:
            raise LibraryExistsError(error.message) from None

    async def _kind(self, store: FolderStore, path: PurePosixPath) -> Literal["file", "folder"]:
        for entry in await self._cache.entries(store):
            if entry.path == path and (entry.kind == "folder" or _is_note(entry)):
                return entry.kind
        msg = f"{path} does not exist."
        raise LibraryNotFoundError(msg)

    async def move(self, body: MoveRequest) -> MoveResult:
        """Rename a note or a folder within its folder. The note-taker's records follow, under
        the `state.json` lock, so it never takes the old name for a deletion."""
        source = library_path(body.source)
        target = library_path(body.target)
        if source.parent != target.parent:
            raise LibraryPathError(SAME_FOLDER)
        store = await self._notebook.store()
        kind = await self._kind(store, source)
        if kind == "file":
            library_path(body.target, note=True)
        _check_new_name(target)
        refused, _ = protection(source, kind)
        if refused is not None:
            raise LibraryProtectedError(refused)
        async with self._state_lock:
            try:
                await store.move(source, target)
            except EntryMissingError as error:
                raise LibraryNotFoundError(error.message) from None
            except EntryExistsError as error:
                raise LibraryExistsError(error.message) from None
            state, broken = await read_state(store)
            if not broken:
                after = moved(state, source, target)
                if after is not state:
                    await store.write(STATE_FILE, dump_state(after))
        if kind == "file" and target.parent == SESSIONS_DIR:
            read = await store.read(target)
            meta = read_session_meta(target, read.text) if read is not None else None
            if meta is not None and meta.notes == "pending":
                self._worker.enqueue_notes(store.root, target)
        return MoveResult(path=str(target))

    async def delete(self, path: str) -> TrashResult:
        """Move the entry into `.trash/`: nothing is ever erased."""
        entry = library_path(path)
        store = await self._notebook.store()
        kind = await self._kind(store, entry)
        _, refused = protection(entry, kind)
        if refused is not None:
            raise LibraryProtectedError(refused)
        try:
            trashed = await store.trash(entry)
        except EntryMissingError as error:
            raise LibraryNotFoundError(error.message) from None
        return TrashResult(trashed_to=str(trashed))

    # ------------------------------------------------------------ search and the panel

    async def _notes(self, store: FolderStore) -> list[tuple[PurePosixPath, str, Stamp]]:
        return [
            (cached.path, cached.text, cached.stamp)
            for cached in await self._cache.texts(store, FOLDER_ROOT, recursive=True)
            if cached.path.suffix == NOTE_SUFFIX
        ]

    async def search(self, query: str) -> SearchResults:
        store = await self._notebook.store()
        root = store.root
        notes = await self._notes(store)
        known = {
            path: view
            for path, _, stamp in notes
            if (view := self._cache.search_view(root, path, stamp)) is not None
        }
        # Folding and matching are CPU work: in a worker thread, so the api stays free meanwhile
        # (a conversation's WebSocket included).
        hits, fresh = await anyio.to_thread.run_sync(partial(_search_notes, query, notes, known))
        for path, view in fresh.items():
            self._cache.keep_search_view(root, path, view)
        return SearchResults(
            results=[
                SearchResult(
                    path=hit.path,
                    title=hit.title,
                    name_match=hit.name_match,
                    snippets=[
                        SearchSnippet(before=before, match=match, after=after)
                        for before, match, after in hit.snippets
                    ],
                )
                for hit in hits
            ]
        )

    async def dashboard(self) -> Dashboard:
        store = await self._notebook.store()
        today = self._now().date()
        metas = await self._cache.session_metas(store)
        days, practised_today = streak({meta.started.date() for meta in metas}, today)
        week_sessions, week_minutes = week_figures(metas, today)
        entries = await self._cache.entries(store)
        existing = {str(entry.path) for entry in entries if entry.kind == "file"}
        state, _ = await read_state(store)
        judged, right, to_do = exercise_stats(state.items, existing)
        goals: list[GoalView] = []
        goals_error: str | None = None
        progress = await store.read(PROGRESS_FILE)
        if progress is not None:
            try:
                active = [
                    goal for goal in read_progress(progress.text).goals if goal.status == "active"
                ]
                goals = [GoalView(id=goal.id, title=goal.title) for goal in active[:GOALS_SHOWN]]
            except BrokenProgressError as error:
                goals_error = str(error)
        mistakes = [
            MistakeView(
                key=count.key,
                label=count.label,
                sessions=count.sessions,
                exercises_path=str(found)
                if str(found := exercises_path(count.key)) in existing
                else None,
            )
            for count in key_counts(metas)[:MISTAKES_SHOWN]
        ]
        notes = sorted(
            (note for note in await self._notes(store) if note[0] != PROGRESS_FILE),
            key=lambda note: note[2].mtime_ns,
            reverse=True,
        )
        recent: list[RecentNote] = []
        for path, text, stamp in notes:
            if len(recent) == RECENT_SHOWN:
                break
            if (modified := _when(stamp)) is None:
                continue  # dated where no calendar goes: not "recent"
            parsed = _parse(text)
            recent.append(
                RecentNote(
                    path=str(path),
                    kind=note_kind(path, parsed.properties),
                    title=note_title(path, parsed.properties, parsed.body),
                    modified=modified,
                )
            )
        return Dashboard(
            streak_days=days,
            practised_today=practised_today,
            week_sessions=week_sessions,
            week_minutes=week_minutes,
            exercises=ExerciseStats(judged=judged, right=right, to_do=to_do),
            goals=goals,
            goals_error=goals_error,
            mistakes=mistakes,
            recent=recent,
        )

    # ------------------------------------------------------------ checking answers

    async def check(self, path: str) -> LibraryFile:
        """Grade the exact answers now and hand the rest to the note-taker's Notes model."""
        note = library_path(path, note=True)
        store = await self._notebook.store()
        if await store.read(note) is None:
            msg = f"{note} does not exist."
            raise LibraryNotFoundError(msg)
        async with self._state_lock:
            state, broken = await read_state(store)
            to_check, matched = await filled(store, state, path=note)
            judged = await write_verdicts_guarded(store, matched) if matched else {}
            if judged and not broken:
                fresh, _ = await read_state(store)
                await store.write(STATE_FILE, dump_state(with_verdicts(fresh, judged)))
        if to_check:
            self._worker.enqueue_check(store.root, note)
        current = await self._current(store, note)
        if current is None:  # pragma: no cover (deleted in the instant after the check)
            msg = f"{note} does not exist."
            raise LibraryNotFoundError(msg)
        return current
