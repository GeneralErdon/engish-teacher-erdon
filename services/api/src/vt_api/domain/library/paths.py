"""Paths the library may reach, new names, the note-taker's protected places and trash names.

A library path is relative and POSIX, with no empty segment, no `..`, no NUL or backslash and no
segment starting with a dot: `.tutor/`, `.trash/`, `.obsidian/` and the like are never reached
through the library.
"""

from collections.abc import Collection
from pathlib import PurePosixPath
from typing import Final, Literal

from vt_api.domain.notebook.paths import EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE, SESSIONS_DIR

PROTECTED_REASON: Final = "The note-taker keeps this here."
NAME_MAX: Final = 120
PATH_MAX: Final = 1024
TRASH_DIR: Final = PurePosixPath(".trash")
NOTE_SUFFIX: Final = ".md"

_FIXED_FOLDERS: Final = frozenset({SESSIONS_DIR, EXERCISES_DIR, GUIDES_DIR})


class LibraryPathError(ValueError):
    """A path or name the library refuses; the message is the `422`'s detail."""

    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


def _has_control(text: str) -> bool:
    return any(ord(char) < 0x20 or ord(char) == 0x7F for char in text)


def _check_segment(segment: str, shown: str) -> None:
    if not segment.strip(" "):
        msg = f"{shown!r} has an empty part."
        raise LibraryPathError(msg)
    if segment == "..":
        msg = f"{shown!r} leads out of the learning folder."
        raise LibraryPathError(msg)
    if segment.startswith("."):
        msg = f"{shown!r} names a hidden entry; names cannot start with a dot."
        raise LibraryPathError(msg)


def library_path(raw: str, *, note: bool = False) -> PurePosixPath:
    """`raw` as a path inside the learning folder, refused when it would leave the folder or
    reach a hidden entry. `note=True` also requires a Markdown file name."""
    if not raw:
        msg = "The path is empty."
        raise LibraryPathError(msg)
    if len(raw) > PATH_MAX:
        msg = f"The path is longer than {PATH_MAX} characters."
        raise LibraryPathError(msg)
    if "\\" in raw or _has_control(raw):
        msg = f"{raw!r} holds a character a path cannot have."
        raise LibraryPathError(msg)
    if raw.startswith("/"):
        msg = f"{raw!r} must be relative to the learning folder."
        raise LibraryPathError(msg)
    for segment in raw.split("/"):
        _check_segment(segment, raw)
    path = PurePosixPath(raw)
    if note and path.suffix != NOTE_SUFFIX:
        msg = f"{raw!r} is not a Markdown note (.md)."
        raise LibraryPathError(msg)
    return path


def note_name(name: str) -> str:
    """A new note's file name: trimmed, `.md` added when missing, one name of at most
    `NAME_MAX` characters."""
    trimmed = name.strip()
    if not trimmed:
        msg = "The name is empty."
        raise LibraryPathError(msg)
    if "/" in trimmed or "\\" in trimmed or _has_control(trimmed):
        msg = "A name cannot hold a slash, a backslash or a control character."
        raise LibraryPathError(msg)
    if trimmed.startswith("."):
        msg = "A name cannot start with a dot."
        raise LibraryPathError(msg)
    if not trimmed.endswith(NOTE_SUFFIX):
        trimmed += NOTE_SUFFIX
    if len(trimmed) > NAME_MAX:
        msg = f"The name is longer than {NAME_MAX} characters."
        raise LibraryPathError(msg)
    return trimmed


def protection(
    path: PurePosixPath, kind: Literal["file", "folder"]
) -> tuple[str | None, str | None]:
    """Why renaming and deleting `path` are refused (`None`: allowed). The note-taker finds its
    material by fixed paths: its folders, `progress.md`, and exercise files named by key."""
    if (kind == "folder" and path in _FIXED_FOLDERS) or (kind == "file" and path == PROGRESS_FILE):
        return PROTECTED_REASON, PROTECTED_REASON
    if kind == "file" and path.parent == EXERCISES_DIR:
        return PROTECTED_REASON, None
    return None, None


def trash_target(
    path: PurePosixPath, kind: Literal["file", "folder"], taken: Collection[str]
) -> PurePosixPath:
    """Where a deleted entry goes: `.trash/<its path>`, numbered ` 2`, ` 3`… (before a file's
    extension, at the end of a folder's name) while that is `taken` (paths relative to the
    folder)."""
    target = TRASH_DIR / path
    if str(target) not in taken:
        return target
    stem, suffix = (target.stem, target.suffix) if kind == "file" else (target.name, "")
    number = 2
    while str(candidate := target.with_name(f"{stem} {number}{suffix}")) in taken:
        number += 1
    return candidate
