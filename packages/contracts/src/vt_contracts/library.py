"""The library: the `/v1/library` REST API between the UI and `api`.

The learning folder shown inside the app: its tree, its notes (read, written only over the
version they were based on), moves and the trash, search, the progress panel's figures and
checking the exercises the learner filled in. Everything is read from the folder in use;
nothing is stored in the database.
"""

from datetime import datetime
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, JsonValue, StringConstraints

type EntryKind = Literal["file", "folder"]
type NoteKind = Literal["session", "exercises", "guide", "progress", "note"]

FILE_TEXT_MAX = 1_000_000
"""Characters a note written through the library may hold."""
LIBRARY_PATH_MAX = 1024

type _LibraryPath = Annotated[str, StringConstraints(min_length=1, max_length=LIBRARY_PATH_MAX)]


class _View(BaseModel):
    model_config = ConfigDict(frozen=True)


class _Body(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")


class Protection(_View):
    """Whether the learner may rename or delete an entry: `None` when allowed, else why not
    (the note-taker finds its own material by these paths)."""

    rename: str | None = None
    delete: str | None = None


class TreeEntry(_View):
    path: str
    kind: EntryKind
    modified: datetime | None
    protection: Protection


class LibraryTree(_View):
    """Body of `GET /v1/library/tree`: every folder and note, as a flat list."""

    entries: list[TreeEntry]


class ExerciseItemView(_View):
    """An exercise item the note-taker wrote and keeps records of, so it can be checked."""

    id: str
    set: int
    number: int
    verdict: Literal["right", "wrong"] | None


class LibraryFile(_View):
    """A note as it is on disk now. Body of `GET`/`PUT /v1/library/file` and of the check's
    `202`."""

    path: str
    text: str
    version: str
    """Changes whenever the file does: a write must carry the version it was based on."""
    title: str
    kind: NoteKind
    properties: dict[str, JsonValue] | None
    """The front matter, as JSON; `None` when the note has none or it cannot be read."""
    properties_error: str | None
    items: list[ExerciseItemView]
    checkable: int
    """Recorded items the learner filled in that have no verdict yet."""
    checking: bool
    """A check of this file's answers is waiting for, or running on, the Notes model."""
    check_error: str | None
    notes_pending: bool
    """A session note the note-taker has not completed yet."""
    protection: Protection


class FileWrite(_Body):
    """Body of `PUT /v1/library/file`."""

    path: _LibraryPath
    text: Annotated[str, StringConstraints(max_length=FILE_TEXT_MAX)]
    version: str | None
    """The version the text was based on; `None` creates the file, only if it does not exist."""


class LibraryConflict(_View):
    """Body of the `409` of `PUT /v1/library/file`: the file changed since `version` (or is
    gone: `current` is `None`). Nothing was written."""

    current: LibraryFile | None


class NewFolder(_Body):
    """Body of `POST /v1/library/folders`."""

    path: _LibraryPath


class MoveRequest(_Body):
    """Body of `POST /v1/library/move`: a rename within the same folder."""

    source: _LibraryPath
    target: _LibraryPath


class MoveResult(_View):
    path: str


class TrashResult(_View):
    """Where the entry went: deleting moves it to `.trash/` in the learning folder."""

    trashed_to: str


class SearchSnippet(_View):
    """The text around a match, in three parts, as the note wrote it."""

    before: str
    match: str
    after: str


class SearchResult(_View):
    path: str
    title: str
    name_match: bool
    snippets: list[SearchSnippet]


class SearchResults(_View):
    """Body of `GET /v1/library/search`: name matches first, then content matches."""

    results: list[SearchResult]


class ExerciseStats(_View):
    judged: int
    right: int
    to_do: int


class GoalView(_View):
    id: str | None
    title: str


class MistakeView(_View):
    key: str
    label: str
    sessions: int
    exercises_path: str | None
    """`exercises/<key>.md` when it exists."""


class RecentNote(_View):
    path: str
    kind: NoteKind
    title: str
    modified: datetime


class Dashboard(_View):
    """Body of `GET /v1/library/dashboard`: the progress panel's figures, computed from the
    folder in the api's local time."""

    streak_days: int
    practised_today: bool
    week_sessions: int
    week_minutes: int
    exercises: ExerciseStats
    goals: list[GoalView]
    goals_error: str | None
    """Why `progress.md` cannot be read, when it cannot."""
    mistakes: list[MistakeView]
    recent: list[RecentNote]


class CheckRequest(_Body):
    """Body of `POST /v1/library/check`."""

    path: _LibraryPath


class FolderListing(_View):
    """Body of `GET /v1/notebook/folders`: the folders inside `path`, on the machine that runs
    the api."""

    path: str
    parent: str | None
    folders: list[str]
