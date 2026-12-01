"""Mistake keys: each mistake the Notes pass finds gets a short stable key, reused across
sessions, so the same mistake adds up instead of being counted as new. Counts come from the
session notes on disk, never from a store: deleting a note lowers them."""

from collections.abc import Collection, Iterable, Sequence
from dataclasses import dataclass
from typing import Final

from vt_api.domain.notebook.paths import slugify
from vt_api.domain.notebook.session import SessionMeta

RECURRING_SESSIONS: Final = 3
_EXAMPLES: Final = 3


@dataclass(frozen=True, slots=True)
class KeyCount:
    key: str
    label: str
    sessions: int
    examples: tuple[str, ...]


def key_counts(metas: Iterable[SessionMeta]) -> list[KeyCount]:
    """Distinct sessions per key, the label from the latest session, a few examples; the most
    frequent first."""
    sessions: dict[str, int] = {}
    labels: dict[str, str] = {}
    examples: dict[str, list[str]] = {}
    for meta in sorted(metas, key=lambda meta: meta.started):
        for key in dict.fromkeys(mistake.key for mistake in meta.mistakes):
            sessions[key] = sessions.get(key, 0) + 1
        for mistake in meta.mistakes:
            labels[mistake.key] = mistake.label
            known = examples.setdefault(mistake.key, [])
            known.extend(example for example in mistake.examples if example not in known)
    return sorted(
        (
            KeyCount(key, labels[key], count, tuple(examples[key][-_EXAMPLES:]))
            for key, count in sessions.items()
        ),
        key=lambda count: (-count.sessions, count.key),
    )


def recurring(counts: Sequence[KeyCount]) -> list[KeyCount]:
    return [count for count in counts if count.sessions >= RECURRING_SESSIONS]


def normalise_key(raw: str, known: Collection[str]) -> str:
    """A model's key as a slug. Known keys are slugs already, so one the model reused comes back
    unchanged and keeps adding up; `known` is what the prompt showed the model."""
    del known  # the prompt asks the model to reuse these; a slug never rewrites one
    return slugify(raw, fallback="mistake")
