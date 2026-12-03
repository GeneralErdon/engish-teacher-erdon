"""What a note is and how it is called: its version, its kind and its title."""

from collections.abc import Mapping
from pathlib import PurePosixPath

from vt_api.domain.notebook.paths import EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE
from vt_contracts.library import NoteKind

_KINDS: dict[object, NoteKind] = {"session": "session", "exercises": "exercises", "guide": "guide"}


def version_of(mtime_ns: int, size: int) -> str:
    """A file's version, from its stamp: any write changes it."""
    return f"{mtime_ns}-{size}"


def note_kind(path: PurePosixPath, properties: Mapping[str, object] | None) -> NoteKind:
    """`progress` for the folder's own `progress.md`; else the front matter's `type`
    (session, exercises, guide); else the agent's folder it sits in; else a plain note."""
    if path == PROGRESS_FILE:
        return "progress"
    declared = properties.get("type") if properties else None
    if isinstance(declared, str) and declared in _KINDS:
        return _KINDS[declared]
    if path.parts[:1] == EXERCISES_DIR.parts:
        return "exercises"
    if path.parts[:1] == GUIDES_DIR.parts:
        return "guide"
    return "note"


def note_title(path: PurePosixPath, properties: Mapping[str, object] | None, body: str) -> str:
    """The front matter's `title`, else the body's first `# ` heading, else the file name."""
    title = properties.get("title") if properties else None
    if isinstance(title, str) and title.strip():
        return title.strip()
    for line in body.splitlines():
        if line.startswith("# ") and (heading := line[2:].strip()):
            return heading
    return path.stem
