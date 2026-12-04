"""Ports for the learning folder: the folder itself (files the learner can also edit) and the
saved notebook settings."""

import builtins
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Final, Literal, Protocol

from vt_contracts.notebook import NotebookSettings


@dataclass(frozen=True, slots=True)
class Stamp:
    """What a file looked like when read: a different stamp means someone wrote it since."""

    mtime_ns: int
    size: int


@dataclass(frozen=True, slots=True)
class FileText:
    text: str
    stamp: Stamp


class FolderUnavailableError(OSError):
    """The folder cannot be created, read or written (missing drive, permissions, disk full).
    `message` is a sentence; `reason` is the system's own words, for messages that say more."""

    def __init__(self, message: str, reason: str | None = None) -> None:
        super().__init__(message)
        self.message = message
        self.reason = reason or message


class PathOutsideFolderError(ValueError):
    """A path that would resolve outside the folder: never read or written."""


@dataclass(frozen=True, slots=True)
class Entry:
    """A folder or a file in the learning folder, with its stamp (a folder's too)."""

    path: PurePosixPath
    kind: Literal["file", "folder"]
    stamp: Stamp


class EntryExistsError(Exception):
    """Something already exists where an entry would be created or moved: nothing changed."""

    def __init__(self, path: PurePosixPath) -> None:
        self.message = f"{path} already exists."
        super().__init__(self.message)


class EntryMissingError(Exception):
    """The entry to move or delete is not there."""

    def __init__(self, path: PurePosixPath) -> None:
        self.message = f"{path} does not exist."
        super().__init__(self.message)


FOLDER_ROOT: Final = PurePosixPath()
"""The learning folder itself, as a directory to scan."""


class FolderStore(Protocol):
    """One learning folder. Every path is relative to it; none may leave it."""

    @property
    def root(self) -> Path: ...

    async def ensure(self) -> None:
        """Create the folder if missing and check that it can be written."""
        ...

    async def read(self, path: PurePosixPath) -> FileText | None:
        """The file's text, or `None` when it does not exist."""
        ...

    async def write(self, path: PurePosixPath, text: str) -> None:
        """Replace the file atomically, creating its folders."""
        ...

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        """Write only if the file still has the `expected` stamp (`None`: only if it does not
        exist). `False`, and nothing written, otherwise."""
        ...

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        """`.md` and `.json` files under `directory`, relative to the folder, sorted."""
        ...

    async def scan(
        self, directory: PurePosixPath = FOLDER_ROOT, *, recursive: bool = True
    ) -> builtins.list[Entry]:
        """Folders and `.md`/`.json` files under `directory` with their stamps, sorted by path;
        dot-entries and links leading out of the folder are skipped. A missing `directory` is
        empty; one that cannot be read raises `FolderUnavailableError`."""
        ...

    async def make_folder(self, path: PurePosixPath) -> None:
        """Create the folder (and its parents); `EntryExistsError` if anything is there."""
        ...

    async def move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        """Rename a file or a folder; never replaces anything (`EntryExistsError`), and
        `EntryMissingError` when `source` is not there."""
        ...

    async def trash(self, path: PurePosixPath) -> PurePosixPath:
        """Move the entry into `.trash/`, numbered when its place there is taken; where it
        went. `EntryMissingError` when it is not there."""
        ...


type FolderStoreFactory = Callable[[Path], FolderStore]


class FolderNotListableError(ValueError):
    """The folder browser was asked for something that is not a readable folder."""

    def __init__(self, path: Path, reason: str) -> None:
        self.message = f"{path} is not a folder that can be read ({reason.rstrip('. ')})."
        super().__init__(self.message)


class FolderBrowser(Protocol):
    """Folders on the machine that runs the api, for choosing the learning folder."""

    async def listing(self, path: Path) -> tuple[Path, Path | None, builtins.list[str]]:
        """`path`, its parent (`None` at the root) and the names of its folders: no files,
        no dot-folders, sorted ignoring case, a few hundred at most."""
        ...


class NotebookSettingsRepository(Protocol):
    async def load(self) -> NotebookSettings | None: ...

    async def save(self, settings: NotebookSettings) -> None: ...
