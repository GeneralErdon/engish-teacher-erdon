"""Mistake keys and recurrence (spec: "Mistake keys and recurrence").

Counts come from the session notes on disk: a key counts once per note however often the note
lists it, and it recurs in 3 or more distinct notes.
"""

import re
from datetime import datetime, timedelta, timezone
from pathlib import PurePosixPath

import pytest

from vt_api.domain.notebook.mistakes import (
    RECURRING_SESSIONS,
    KeyCount,
    key_counts,
    normalise_key,
    recurring,
)
from vt_api.domain.notebook.session import NoteMistake, SessionMeta

BUENOS_AIRES = timezone(timedelta(hours=-3))
PAST = "past-simple-irregular"


def _note(day: int, *mistakes: NoteMistake) -> SessionMeta:
    return SessionMeta(
        path=PurePosixPath(f"sessions/2026-12-{day:02d}-1530.md"),
        started=datetime(2026, 12, day, 15, 30, tzinfo=BUENOS_AIRES),
        notes="done",
        attempts=1,
        title=None,
        summary=None,
        mistakes=mistakes,
    )


FIRST = _note(
    1,
    NoteMistake(PAST, "Past simple (irregular)", ("I goed → I went",)),
    NoteMistake("articles", "Articles", ("a interview → an interview",)),
    NoteMistake(PAST, "Past simple (irregular)", ("I seed → I saw",)),
)
SECOND = _note(2, NoteMistake(PAST, "Irregular past", ("I buyed → I bought",)))
THIRD = _note(3, NoteMistake(PAST, "Irregular past simple", ("I thinked → I thought",)))
PAST_EXAMPLES = {"I goed → I went", "I seed → I saw", "I buyed → I bought", "I thinked → I thought"}


def test_recurring_sessions_is_three() -> None:
    assert RECURRING_SESSIONS == 3


def test_key_counts_distinct_sessions() -> None:
    two = key_counts([FIRST, SECOND])

    # FIRST lists the key twice: it still counts as one session.
    assert [(count.key, count.sessions) for count in two] == [(PAST, 2), ("articles", 1)]
    assert recurring(two) == []

    three = key_counts([FIRST, SECOND, THIRD])

    assert [count.key for count in recurring(three)] == [PAST]
    assert recurring(three)[0].sessions == 3


def test_key_counts_takes_the_label_from_the_most_recent_session() -> None:
    assert key_counts([FIRST, SECOND])[0].label == "Irregular past"
    assert key_counts([THIRD, FIRST, SECOND])[0].label == "Irregular past simple"
    assert key_counts([SECOND, THIRD, FIRST])[0].label == "Irregular past simple"


def test_key_counts_collects_up_to_three_examples() -> None:
    past = key_counts([FIRST, SECOND, THIRD])[0]

    assert isinstance(past.examples, tuple)
    assert len(past.examples) == 3
    assert set(past.examples) <= PAST_EXAMPLES


def test_key_counts_of_one_note() -> None:
    note = _note(1, NoteMistake("articles", "Articles", ("a interview → an interview",)))

    assert key_counts([note]) == [
        KeyCount(
            key="articles", label="Articles", sessions=1, examples=("a interview → an interview",)
        )
    ]


def test_key_counts_sorts_by_sessions_then_key() -> None:
    def mistake(key: str) -> NoteMistake:
        return NoteMistake(key, key.replace("-", " ").capitalize(), ())

    notes = [
        _note(1, mistake("prepositions"), mistake("articles"), mistake(PAST)),
        _note(2, mistake("prepositions"), mistake(PAST), mistake("articles")),
        _note(3, mistake("word-order"), mistake(PAST)),
    ]

    counts = key_counts(notes)

    assert [(count.key, count.sessions) for count in counts] == [
        (PAST, 3),
        ("articles", 2),
        ("prepositions", 2),
        ("word-order", 1),
    ]


def test_key_counts_of_nothing() -> None:
    assert key_counts([]) == []
    assert key_counts([_note(1), _note(2)]) == []


def test_recurring_keeps_three_or_more_sessions_in_order() -> None:
    counts = [
        KeyCount(key="a", label="A", sessions=5, examples=()),
        KeyCount(key="b", label="B", sessions=3, examples=()),
        KeyCount(key="c", label="C", sessions=2, examples=()),
        KeyCount(key="d", label="D", sessions=1, examples=()),
    ]

    assert [count.key for count in recurring(counts)] == ["a", "b"]
    assert recurring([]) == []


@pytest.mark.parametrize(
    ("raw", "known", "expected"),
    [
        ("Past simple (irregular)", set(), PAST),
        ("Past Simple Irregular", {PAST}, PAST),
        (PAST, {PAST}, PAST),
        ("Artículos", set(), "articulos"),
        ("Artículos", {"articles"}, "articulos"),
        ("../../etc", set(), "etc"),
    ],
)
def test_normalise_key_slugifies(raw: str, known: set[str], expected: str) -> None:
    assert normalise_key(raw, known) == expected


@pytest.mark.parametrize("raw", ["", "   ", "…", "../.."])
def test_normalise_key_is_never_empty(raw: str) -> None:
    assert re.fullmatch(r"[a-z0-9-]+", normalise_key(raw, set()))


# ---------------------------------------------------------------- audit


def test_key_counts_reads_any_iterable_once() -> None:
    counts = key_counts(note for note in [FIRST, SECOND, THIRD])

    assert [(count.key, count.sessions) for count in counts] == [(PAST, 3), ("articles", 1)]


def test_key_counts_examples_are_distinct() -> None:
    again = _note(4, NoteMistake(PAST, "Irregular past simple", ("I goed → I went",)))
    same = _note(5, NoteMistake(PAST, "Irregular past simple", ("I goed → I went",)))

    past = key_counts([again, same])[0]

    assert past.sessions == 2
    assert past.examples == ("I goed → I went",)


def test_key_counts_keeps_spanish_labels_and_examples() -> None:
    note = _note(
        1,
        NoteMistake("ser-estar", "Ser / estar", ("Soy cansado → Estoy cansado",)),
        NoteMistake("ser-estar", "Ser y estar", ("Es en Madrid → Está en Madrid",)),
    )

    assert key_counts([note]) == [
        KeyCount(
            key="ser-estar",
            label="Ser y estar",  # the later entry of the same note
            sessions=1,
            examples=("Soy cansado → Estoy cansado", "Es en Madrid → Está en Madrid"),
        )
    ]


@pytest.mark.parametrize("known", [{PAST}, {PAST, "articles"}])
def test_normalise_key_returns_every_known_slug_unchanged(known: set[str]) -> None:
    for key in known:
        assert normalise_key(key, known) == key
    assert normalise_key("  PAST simple -- IRREGULAR  ", known) == PAST
