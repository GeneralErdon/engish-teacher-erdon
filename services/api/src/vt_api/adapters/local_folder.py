"""The learning folder on the local disk. Writes are atomic (a temporary file beside the target,
then `os.replace`), so the learner's editor never sees half a file, and no path may resolve
outside the folder, symlinks included. Blocking file work runs in a worker thread."""

import builtins
import contextlib
import os
import stat
import tempfile
from pathlib import Path, PurePosixPath
from typing import Literal

import anyio

from vt_api.domain.library.paths import TRASH_DIR, trash_target
from vt_api.ports.notebook import (
    FOLDER_ROOT,
    Entry,
    EntryExistsError,
    EntryMissingError,
    FileText,
    FolderUnavailableError,
    PathOutsideFolderError,
    Stamp,
)

_LISTED = frozenset({".md", ".json"})


def _process_umask() -> int:
    current = os.umask(0)
    os.umask(current)
    return current


_NEW_FILE_MODE = 0o666 & ~_process_umask()
"""What `open()` would give a new file: `mkstemp`'s private 0600 is only for the moment it is a
temporary file."""


def _unavailable(error: OSError, doing: str) -> FolderUnavailableError:
    reason = error.strerror or str(error)
    return FolderUnavailableError(
        f"The learning folder could not be {doing}: {reason}.", reason=reason
    )


class LocalFolderStore:
    def __init__(self, root: Path) -> None:
        self._root = root

    @property
    def root(self) -> Path:
        return self._root

    @staticmethod
    def _check(path: PurePosixPath, *, file: bool = True) -> None:
        """What can be refused from the text alone, on the event loop: anything touching the
        disk (resolving links) waits for the worker thread, so a hung drive cannot freeze the
        conversations."""
        if path.is_absolute() or ".." in path.parts or (file and not path.parts):
            msg = f"{path} is not inside the learning folder."
            raise PathOutsideFolderError(msg)

    def _target(self, path: PurePosixPath, *, file: bool = True) -> Path:
        """The file (or, with `file=False`, folder) on disk for `path`, refusing anything that
        leaves the folder. Checked again in the worker thread, right before the disk is touched,
        so a folder swapped for a link in between is caught."""
        self._check(path, file=file)
        target = self._root / path
        root = self._root.resolve()
        resolved = target.resolve()
        if resolved != root and root not in resolved.parents:
            msg = f"{path} leads outside the learning folder."
            raise PathOutsideFolderError(msg)
        return target

    async def ensure(self) -> None:
        await anyio.to_thread.run_sync(self._ensure)

    def _ensure(self) -> None:
        try:
            self._root.mkdir(parents=True, exist_ok=True)
            handle, probe = tempfile.mkstemp(dir=self._root, prefix=".probe-")
            os.close(handle)
            Path(probe).unlink()
        except OSError as error:
            raise _unavailable(error, "used") from None
        except ValueError as error:  # a path the system refuses, such as one with a NUL
            reason = str(error)
            raise FolderUnavailableError(
                f"The learning folder could not be used: {reason}.", reason=reason
            ) from None

    async def read(self, path: PurePosixPath) -> FileText | None:
        self._check(path)
        return await anyio.to_thread.run_sync(self._read, path)

    def _read(self, path: PurePosixPath) -> FileText | None:
        target = self._target(path)
        try:
            with target.open("rb") as handle:
                # The stamp of the very bytes read: one taken after could belong to a newer
                # version, and a guarded write would then replace the learner's edit.
                status = os.fstat(handle.fileno())
                data = handle.read()
        except FileNotFoundError, NotADirectoryError:
            return None
        except OSError as error:
            raise _unavailable(error, "read") from None
        return FileText(
            text=data.decode("utf-8-sig", errors="replace"),
            stamp=Stamp(mtime_ns=status.st_mtime_ns, size=status.st_size),
        )

    async def write(self, path: PurePosixPath, text: str) -> None:
        self._check(path)
        await anyio.to_thread.run_sync(self._write, path, text)

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        self._check(path)
        return await anyio.to_thread.run_sync(self._write_if_unchanged, path, text, expected)

    def _write_if_unchanged(self, path: PurePosixPath, text: str, expected: Stamp | None) -> bool:
        target = self._target(path)
        try:
            status = target.stat()
        except FileNotFoundError, NotADirectoryError:
            current = None
        except OSError as error:
            raise _unavailable(error, "read") from None
        else:
            current = Stamp(mtime_ns=status.st_mtime_ns, size=status.st_size)
        if current != expected:
            return False
        self._write(path, text)
        return True

    def _write(self, path: PurePosixPath, text: str) -> None:
        target = self._target(path)
        data = text.encode("utf-8", errors="replace")
        temporary: str | None = None
        try:
            target.parent.mkdir(parents=True, exist_ok=True)
            self._target(path)  # the folders just made (or found) still lead inside
            try:
                mode = stat.S_IMODE(target.stat().st_mode)  # a rewrite keeps the file's mode
            except FileNotFoundError:
                mode = _NEW_FILE_MODE
            handle, temporary = tempfile.mkstemp(dir=target.parent, prefix=f".{target.name}.")
            os.fchmod(handle, mode)
            with os.fdopen(handle, "wb") as file:
                file.write(data)
            Path(temporary).replace(target)
            temporary = None
        except OSError as error:
            raise _unavailable(error, "written") from None
        finally:
            if temporary is not None:
                with contextlib.suppress(OSError):
                    Path(temporary).unlink()

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        self._check(directory, file=False)
        return await anyio.to_thread.run_sync(self._list, directory, recursive)

    def _list(self, directory: PurePosixPath, recursive: bool) -> builtins.list[PurePosixPath]:
        start = self._target(directory, file=False)
        if not start.is_dir():
            return []
        try:
            next(start.iterdir(), None)  # an unreadable folder is reported, not listed empty
        except OSError as error:
            raise _unavailable(error, "read") from None
        root = self._root.resolve()
        found: builtins.list[PurePosixPath] = []
        for folder, subfolders, files in os.walk(start):
            # Dot-folders (`.tutor`, `.obsidian`, `.git`) are not the learner's material.
            subfolders[:] = sorted(name for name in subfolders if not name.startswith("."))
            if not recursive:
                subfolders.clear()
            for name in files:
                path = Path(folder) / name
                if path.suffix not in _LISTED or name.startswith("."):
                    continue
                resolved = path.resolve()
                if root not in resolved.parents:
                    continue  # a link leading out of the folder is not listed, so never read
                found.append(PurePosixPath(path.relative_to(self._root).as_posix()))
        return sorted(found)

    # ------------------------------------------------------------ the library's operations

    async def scan(
        self, directory: PurePosixPath = FOLDER_ROOT, *, recursive: bool = True
    ) -> builtins.list[Entry]:
        self._check(directory, file=False)
        return await anyio.to_thread.run_sync(self._scan, directory, recursive)

    def _scan(self, directory: PurePosixPath, recursive: bool) -> builtins.list[Entry]:
        start = self._target(directory, file=False)
        if not start.is_dir():
            return []
        try:
            next(start.iterdir(), None)  # an unreadable folder is reported, not listed empty
        except OSError as error:
            raise _unavailable(error, "read") from None
        root = self._root.resolve()
        found: builtins.list[Entry] = []
        for folder, subfolders, files in os.walk(start):
            kept: builtins.list[str] = []
            for name in sorted(subfolders):
                path = Path(folder) / name
                if name.startswith(".") or not _utf8(name) or not _inside(path, root):
                    continue
                kept.append(name)
                if (entry := self._entry(path, "folder")) is not None:
                    found.append(entry)
            subfolders[:] = kept if recursive else []
            for name in files:
                path = Path(folder) / name
                if (
                    path.suffix not in _LISTED
                    or name.startswith(".")
                    or not _utf8(name)
                    or not _inside(path, root)
                ):
                    continue
                if (entry := self._entry(path, "file")) is not None:
                    found.append(entry)
        return sorted(found, key=lambda entry: entry.path)

    def _entry(self, path: Path, kind: Literal["file", "folder"]) -> Entry | None:
        try:
            status = path.stat()
        except OSError:
            return None  # gone since it was listed, or a dangling link
        return Entry(
            path=PurePosixPath(path.relative_to(self._root).as_posix()),
            kind=kind,
            stamp=Stamp(mtime_ns=status.st_mtime_ns, size=status.st_size),
        )

    async def make_folder(self, path: PurePosixPath) -> None:
        self._check(path)
        await anyio.to_thread.run_sync(self._make_folder, path)

    def _make_folder(self, path: PurePosixPath) -> None:
        target = self._target(path, file=False)
        if target.exists() or target.is_symlink():
            raise EntryExistsError(path)
        try:
            target.mkdir(parents=True)
        except FileExistsError:
            raise EntryExistsError(path) from None
        except OSError as error:
            raise _unavailable(error, "written") from None
        self._target(path, file=False)  # the folders made still lead inside

    async def move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        self._check(source)
        self._check(target)
        await anyio.to_thread.run_sync(self._move, source, target)

    def _move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        if source in target.parents:  # refused before any folder on the way is made
            msg = "A folder cannot be moved into itself."
            raise FolderUnavailableError(msg, reason=msg)
        origin = self._target(source)
        destination = self._target(target)
        if not (origin.exists() or origin.is_symlink()):
            raise EntryMissingError(source)
        if destination.exists() or destination.is_symlink():
            raise EntryExistsError(target)  # `rename` would replace a file or an empty folder
        try:
            destination.parent.mkdir(parents=True, exist_ok=True)
            self._target(target)  # the folders made (or found) still lead inside
            origin.rename(destination)
        except OSError as error:
            raise _unavailable(error, "written") from None

    async def trash(self, path: PurePosixPath) -> PurePosixPath:
        self._check(path)
        return await anyio.to_thread.run_sync(self._trash, path)

    def _trash(self, path: PurePosixPath) -> PurePosixPath:
        origin = self._target(path)
        if not (origin.exists() or origin.is_symlink()):
            raise EntryMissingError(path)
        kind: Literal["file", "folder"] = "folder" if origin.is_dir() else "file"
        place = TRASH_DIR / path.parent
        here = self._target(place, file=False)  # a `.trash` leading out is refused, not made
        try:
            taken = (
                {str(place / child.name) for child in here.iterdir()} if here.is_dir() else set()
            )
        except OSError as error:
            raise _unavailable(error, "read") from None
        destination = trash_target(path, kind, taken)
        self._move(path, destination)
        return destination


def _utf8(name: str) -> bool:
    """Whether a name read from the disk is text: one that is not valid UTF-8 comes back with
    surrogate escapes, which no JSON answer can carry."""
    try:
        name.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _inside(path: Path, root: Path) -> bool:
    """Whether `path`, links followed, is still inside the folder `root` (already resolved)."""
    resolved = path.resolve()
    return resolved == root or root in resolved.parents
