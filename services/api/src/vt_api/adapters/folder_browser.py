"""Folders on the machine that runs the api, for Settings' folder browser: names only, never a
file. The disk is touched only in a worker thread."""

import builtins
import os
from pathlib import Path
from typing import Final

import anyio

from vt_api.ports.notebook import FolderNotListableError

LISTED_MAX: Final = 500


class LocalFolderBrowser:
    async def listing(self, path: Path) -> tuple[Path, Path | None, builtins.list[str]]:
        return await anyio.to_thread.run_sync(self._listing, path)

    @staticmethod
    def _listing(path: Path) -> tuple[Path, Path | None, builtins.list[str]]:
        if not path.exists():
            raise FolderNotListableError(path, "it does not exist")
        if not path.is_dir():
            raise FolderNotListableError(path, "it is not a folder")
        try:
            with os.scandir(path) as entries:
                names = [
                    entry.name
                    for entry in entries
                    if not entry.name.startswith(".") and _utf8(entry.name) and _is_folder(entry)
                ]
        except OSError as error:
            raise FolderNotListableError(path, error.strerror or str(error)) from None
        names.sort(key=str.casefold)
        parent = path.parent if path.parent != path else None
        return path, parent, names[:LISTED_MAX]


def _utf8(name: str) -> bool:
    """A name that is not valid UTF-8 (surrogate escapes) cannot be shown or sent back."""
    try:
        name.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _is_folder(entry: os.DirEntry[str]) -> bool:
    try:
        return entry.is_dir()
    except OSError:
        return False
