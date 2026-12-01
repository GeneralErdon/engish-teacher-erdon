"""Ports for the learning folder: the folder itself (files the learner can also edit) and the
saved notebook settings."""

import builtins
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Protocol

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


type FolderStoreFactory = Callable[[Path], FolderStore]


class NotebookSettingsRepository(Protocol):
    async def load(self) -> NotebookSettings | None: ...

    async def save(self, settings: NotebookSettings) -> None: ...
