"""Where everything lives in the learning folder. Every path the api writes is built here, from
fixed folder names and slugs, so model text never becomes a path as it is."""

import re
import unicodedata
from collections.abc import Collection
from datetime import datetime
from pathlib import PurePosixPath
from typing import Final

SESSIONS_DIR: Final = PurePosixPath("sessions")
EXERCISES_DIR: Final = PurePosixPath("exercises")
GUIDES_DIR: Final = PurePosixPath("guides")
PROGRESS_FILE: Final = PurePosixPath("progress.md")
STATE_FILE: Final = PurePosixPath(".tutor/state.json")
SLUG_MAX: Final = 60

_NOT_SLUG = re.compile(r"[^a-z0-9]+")


def _slug(text: str) -> str:
    folded = unicodedata.normalize("NFKD", text)
    plain = "".join(char for char in folded if not unicodedata.combining(char))
    return _NOT_SLUG.sub("-", plain.lower()).strip("-")[:SLUG_MAX].strip("-")


def slugify(text: str, *, fallback: str = "untitled") -> str:
    """`[a-z0-9-]`, at most `SLUG_MAX` characters, never empty: accents folded, the rest dashes."""
    return _slug(text) or _slug(fallback) or "untitled"


def session_path(started: datetime, taken: Collection[str]) -> PurePosixPath:
    """`sessions/YYYY-MM-DD-HHMM.md` in the start's own time zone; `-2`, `-3`… when `taken`
    (relative paths, as `str()` of a path) already holds it."""
    stem = started.strftime("%Y-%m-%d-%H%M")
    path = SESSIONS_DIR / f"{stem}.md"
    number = 2
    while str(path) in taken:
        path = SESSIONS_DIR / f"{stem}-{number}.md"
        number += 1
    return path


def exercises_path(key: str) -> PurePosixPath:
    return EXERCISES_DIR / f"{slugify(key)}.md"


def guide_path(category: str, slug: str) -> PurePosixPath:
    return GUIDES_DIR / slugify(category) / f"{slugify(slug)}.md"
