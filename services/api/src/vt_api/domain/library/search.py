"""Search by name and by content, ignoring case and accents.

The text is folded character by character, keeping where each folded character came from, so
a match found in the folded text is shown with the note's own characters around it (a letter
such as `ß` folds to two).
"""

import unicodedata
from bisect import bisect_left
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import PurePosixPath
from typing import Final

MIN_QUERY: Final = 2
"""Folded characters a query needs before anything is searched."""


@dataclass(frozen=True, slots=True)
class Hit:
    path: str
    title: str
    name_match: bool
    snippets: tuple[tuple[str, str, str], ...]
    """`(before, match, after)`, each as the note wrote it."""


def _fold_char(char: str) -> str:
    plain = "".join(
        part for part in unicodedata.normalize("NFKD", char) if not unicodedata.combining(part)
    )
    return plain.casefold()


def fold(text: str) -> str:
    """`text` without case or accents: `Guía` → `guia`, `Straße` → `strasse`. The same as folding
    it character by character (decomposing, dropping the marks and folding the case are each
    character by character), in one pass over the whole text."""
    decomposed = unicodedata.normalize("NFKD", text)
    return "".join(char for char in decomposed if not unicodedata.combining(char)).casefold()


def _folded_with_origins(text: str) -> tuple[str, list[int]]:
    """The folded text, and for each of its characters the index of the original one."""
    folded: list[str] = []
    origins: list[int] = []
    for index, char in enumerate(text):
        piece = _fold_char(char)
        folded.append(piece)
        origins.extend([index] * len(piece))
    return "".join(folded), origins


def _snippets(
    query: str, text: str, *, per_note: int, width: int
) -> tuple[tuple[str, str, str], ...]:
    folded, origins = _folded_with_origins(text)
    side = width // 2
    found: list[tuple[str, str, str]] = []
    start = folded.find(query)
    while start != -1 and len(found) < per_note:
        first = origins[start]
        last = origins[start + len(query) - 1] + 1
        # Marks that fold to nothing (a decomposed accent) belong to the letter before them.
        while last < len(text) and not _fold_char(text[last]):
            last += 1
        found.append(
            (text[max(0, first - side) : first], text[first:last], text[last : last + side])
        )
        # The next match is looked for past this snippet's text, so two snippets never show the
        # same match. `origins` never decreases, so where that text ends is a bisection.
        start = folded.find(query, bisect_left(origins, last + side))
    return tuple(found)


def search(
    query: str,
    notes: Iterable[tuple[str, str, str]],
    *,
    folded: Mapping[str, str] | None = None,
    limit: int = 50,
    per_note: int = 2,
    width: int = 120,
) -> list[Hit]:
    """Notes (`(path, title, text)`) whose title or file name holds `query` come first, then
    those whose text does; at most `limit`, each with up to `per_note` snippets of about `width`
    characters.

    `folded` holds the notes' texts already folded, by path (as `fold` gives them): a note
    whose folded text lacks the query is passed over without the per-character work."""
    wanted = fold(query.strip())
    if len(wanted) < MIN_QUERY:
        return []
    by_name: list[Hit] = []
    by_text: list[Hit] = []
    for path, title, text in notes:
        name_match = wanted in fold(title) or wanted in fold(PurePosixPath(path).stem)
        haystack = folded.get(path) if folded is not None else None
        if haystack is None:
            haystack = fold(text)
        snippets = (
            _snippets(wanted, text, per_note=per_note, width=width) if wanted in haystack else ()
        )
        if name_match:
            by_name.append(Hit(path, title, True, snippets))
        elif snippets:
            by_text.append(Hit(path, title, False, snippets))
    return [*by_name, *by_text][:limit]
