"""The panel's figures, computed from the folder alone (spec: "The panel and index").

- The streak counts consecutive calendar days with a session, and stays alive when the last one
  was today or yesterday.
- This week counts the sessions started since Monday 00:00, and practice time sums
  `ended - started` in whole minutes, with a missing or earlier `ended` counted as 0.
- Exercises count the items `state.json` records in files that still exist.
"""

import os
import time
from collections.abc import Iterator
from datetime import UTC, date, datetime, timedelta, timezone
from pathlib import PurePosixPath

import pytest

from vt_api.domain.library.dashboard import exercise_stats, streak, week_figures
from vt_api.domain.notebook.session import SessionMeta, read_session_meta
from vt_api.domain.notebook.state import ExerciseItemRecord

BUENOS_AIRES = timezone(timedelta(hours=-3))
TODAY = date(2026, 12, 2)  # a Wednesday: the week began on Monday 2026-11-30


def test_today_is_a_wednesday() -> None:
    assert TODAY.isoweekday() == 3


# ---------------------------------------------------------------- the streak


@pytest.mark.parametrize(
    ("days", "expected"),
    [
        ({date(2026, 12, 2), date(2026, 12, 1), date(2026, 11, 30)}, (3, True)),
        ({date(2026, 12, 1), date(2026, 11, 30)}, (2, False)),  # alive: "Practise today"
        ({date(2026, 11, 29)}, (0, False)),  # the day before yesterday: broken
        (set(), (0, False)),
        ({date(2026, 12, 2)}, (1, True)),
        ({date(2026, 12, 2), date(2026, 11, 30), date(2026, 11, 29)}, (1, True)),  # a gap
    ],
    ids=["three days", "until yesterday", "broken", "none", "only today", "a gap"],
)
def test_streak(days: set[date], expected: tuple[int, bool]) -> None:
    assert streak(days, TODAY) == expected


# ---------------------------------------------------------------- this week


@pytest.fixture
def local_zone_minus_3() -> Iterator[None]:
    """The api's local time zone is UTC-3, the sessions' own offset, so a session's day is the
    same whether it is read in its own offset or in local time. A POSIX TZ string, so it needs
    no time zone database on the machine."""
    saved = os.environ.get("TZ")
    os.environ["TZ"] = "ART3"
    time.tzset()
    try:
        yield
    finally:
        if saved is None:
            del os.environ["TZ"]
        else:
            os.environ["TZ"] = saved
        time.tzset()


def _at(day: date, hour: int, minute: int, second: int = 0) -> datetime:
    return datetime(day.year, day.month, day.day, hour, minute, second, tzinfo=BUENOS_AIRES)


def _session(started: datetime, ended: datetime | None) -> SessionMeta:
    return SessionMeta(
        path=PurePosixPath(f"sessions/{started:%Y-%m-%d-%H%M}.md"),
        started=started,
        notes="done",
        attempts=1,
        title=None,
        summary=None,
        ended=ended,
    )


MONDAY = date(2026, 11, 30)
TUESDAY = date(2026, 12, 1)
SUNDAY = date(2026, 11, 29)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_week_figures_count_from_monday() -> None:
    metas = [
        _session(_at(MONDAY, 9, 0), _at(MONDAY, 9, 25)),  # 25 minutes
        _session(_at(TUESDAY, 18, 0), _at(TUESDAY, 18, 10)),  # 10 minutes
        _session(_at(SUNDAY, 18, 0), _at(SUNDAY, 19, 0)),  # last week
    ]

    assert week_figures(metas, TODAY) == (2, 35)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_the_week_starts_at_monday_midnight() -> None:
    metas = [
        _session(_at(SUNDAY, 23, 59), _at(MONDAY, 0, 20)),  # started last week
        _session(_at(MONDAY, 0, 1), _at(MONDAY, 0, 11)),
    ]

    assert week_figures(metas, TODAY) == (1, 10)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_a_session_without_a_usable_end_counts_with_no_minutes() -> None:
    metas = [
        _session(_at(TODAY, 9, 0), None),  # no readable `ended`
        _session(_at(TODAY, 10, 0), _at(TODAY, 9, 0)),  # `ended` before `started`
    ]

    assert week_figures(metas, TODAY) == (2, 0)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_practice_time_rounds_down_to_whole_minutes() -> None:
    assert week_figures([_session(_at(TODAY, 9, 0), _at(TODAY, 9, 10, 59))], TODAY) == (1, 10)
    assert week_figures([_session(_at(TODAY, 9, 0), _at(TODAY, 9, 0, 59))], TODAY) == (1, 0)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_a_week_without_sessions() -> None:
    assert week_figures([], TODAY) == (0, 0)
    assert week_figures([_session(_at(SUNDAY, 12, 0), _at(SUNDAY, 13, 0))], TODAY) == (0, 0)


# ---------------------------------------------------------------- exercises

EXISTING = "exercises/past-simple-irregular.md"
GONE = "exercises/articles.md"


def _item(path: str, number: int, verdict: str | None) -> ExerciseItemRecord:
    key = PurePosixPath(path).stem
    return ExerciseItemRecord.model_validate(
        {
            "id": f"{key}/1/{number}",
            "path": path,
            "set": 1,
            "number": number,
            "prompt": "Yesterday I ____ (go) to the office.",
            "answers": ["went"],
            "verdict": verdict,
        }
    )


def test_exercise_stats_count_judged_right_and_to_do() -> None:
    items = [_item(EXISTING, 1, "right"), _item(EXISTING, 2, "wrong"), _item(EXISTING, 3, None)]

    assert exercise_stats(items, {EXISTING}) == (2, 1, 1)


def test_exercise_stats_ignore_items_of_files_that_are_gone() -> None:
    items = [
        _item(EXISTING, 1, "right"),
        _item(EXISTING, 2, "wrong"),
        _item(EXISTING, 3, None),
        _item(GONE, 1, "right"),
        _item(GONE, 2, "wrong"),
        _item(GONE, 3, None),
    ]

    assert exercise_stats(items, {EXISTING, "progress.md"}) == (2, 1, 1)
    assert exercise_stats(items, set()) == (0, 0, 0)


def test_no_exercises_yet() -> None:
    assert exercise_stats([], {EXISTING}) == (0, 0, 0)


# ---------------------------------------------------------------- audit: the streak's calendar


@pytest.mark.parametrize(
    ("days", "today", "expected"),
    [
        ({date(2026, 12, 1), date(2026, 11, 30), date(2026, 11, 29)}, date(2026, 12, 1), (3, True)),
        (
            {date(2027, 1, 2), date(2027, 1, 1), date(2026, 12, 31), date(2026, 12, 30)},
            date(2027, 1, 2),
            (4, True),
        ),
        ({date(2026, 12, 31), date(2026, 12, 30)}, date(2027, 1, 1), (2, False)),
        ({date(2028, 3, 1), date(2028, 2, 29), date(2028, 2, 28)}, date(2028, 3, 1), (3, True)),
        ({date(2027, 3, 1), date(2027, 2, 28)}, date(2027, 3, 1), (2, True)),
    ],
    ids=["month", "year", "alive across the year", "leap day", "no leap day"],
)
def test_the_streak_crosses_months_and_years(
    days: set[date], today: date, expected: tuple[int, bool]
) -> None:
    assert streak(days, today) == expected


def test_two_sessions_on_one_day_are_one_day() -> None:
    # The days may come one per session, repeated.
    days = [date(2026, 12, 2), date(2026, 12, 2), date(2026, 12, 1), date(2026, 12, 1)]

    assert streak(days, TODAY) == (2, True)


def test_a_long_streak() -> None:
    days = {TODAY - timedelta(days=n) for n in range(400)}

    assert streak(days, TODAY) == (400, True)
    assert streak(days - {TODAY}, TODAY) == (399, False)


# ---------------------------------------------------------------- audit: the week's calendar


@pytest.mark.usefixtures("local_zone_minus_3")
def test_the_week_crosses_the_year() -> None:
    friday = date(2027, 1, 1)
    metas = [
        _session(_at(date(2026, 12, 28), 9, 0), _at(date(2026, 12, 28), 9, 5)),  # Monday
        _session(_at(date(2026, 12, 31), 23, 0), _at(date(2026, 12, 31), 23, 30)),
        _session(_at(friday, 0, 30), _at(friday, 0, 40)),
        _session(_at(date(2026, 12, 27), 9, 0), _at(date(2026, 12, 27), 10, 0)),  # Sunday before
    ]

    assert friday.isoweekday() == 5
    assert week_figures(metas, friday) == (3, 45)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_on_a_monday_the_week_is_that_day() -> None:
    metas = [
        _session(_at(MONDAY, 7, 0), _at(MONDAY, 7, 15)),
        _session(_at(SUNDAY, 22, 0), _at(SUNDAY, 22, 45)),
    ]

    assert week_figures(metas, MONDAY) == (1, 15)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_on_a_sunday_the_week_reaches_back_to_monday() -> None:
    sunday = date(2026, 12, 6)
    metas = [
        _session(_at(MONDAY, 0, 0), _at(MONDAY, 0, 10)),
        _session(_at(sunday, 23, 59), _at(sunday, 23, 59, 59)),
        _session(_at(SUNDAY, 23, 59), _at(MONDAY, 0, 30)),  # the Sunday before: last week
    ]

    assert sunday.isoweekday() == 7
    assert week_figures(metas, sunday) == (2, 10)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_practice_time_compares_instants_not_clock_readings() -> None:
    # Started at 09:00 in UTC-3 and ended at 12:25 in UTC: 25 minutes, not 3 h 25.
    started = _at(TODAY, 9, 0)
    ended = datetime(2026, 12, 2, 12, 25, tzinfo=UTC)

    assert week_figures([_session(started, ended)], TODAY) == (1, 25)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_a_session_past_midnight_counts_whole_on_its_start_day() -> None:
    metas = [_session(_at(TUESDAY, 23, 50), _at(TODAY, 0, 20))]

    assert week_figures(metas, TODAY) == (1, 30)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_an_end_equal_to_the_start_adds_nothing() -> None:
    assert week_figures([_session(_at(TODAY, 9, 0), _at(TODAY, 9, 0))], TODAY) == (1, 0)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_practice_time_floors_the_sum_not_each_session() -> None:
    # Spec: "The sum of `ended - started` for this week's sessions, in minutes": three
    # sessions of 10 min 40 s are 32 minutes, not 3 x 10.
    metas = [_session(_at(TODAY, hour, 0), _at(TODAY, hour, 10, 40)) for hour in (9, 12, 18)]

    assert week_figures(iter(metas), TODAY) == (3, 32)


NOTE = "---\ntype: session\nstarted: {started}\n{ended}notes: done\n---\n\n## Conversation\n"


@pytest.mark.usefixtures("local_zone_minus_3")
def test_hand_made_session_notes_count_what_they_can() -> None:
    # Review Focus 4 at the rules' level: notes as `read_session_meta` reads them, with no
    # offset, another offset, no end, an end before the start, and a date-only end. None of
    # them may raise (a naive end against an aware start would): the panel never answers 500.
    notes = [
        ("2026-12-01T09:00:00", "ended: 2026-12-01T09:25:00\n"),  # 25 min, both naive
        ("'2026-12-01T10:00:00-03:00'", "ended: '2026-12-01T10:10:00'\n"),  # 10 min, end naive
        ("'2026-12-02T12:00:00+00:00'", "ended: '2026-12-02T09:20:00-03:00'\n"),  # 20 min
        ("'2026-12-02T15:00:00-03:00'", ""),  # no end
        ("'2026-12-02T16:00:00-03:00'", "ended: '2026-12-02T15:00:00-03:00'\n"),  # before
        ("'2026-12-02T17:00:00-03:00'", "ended: 2026-12-02\n"),  # midnight: before
        ("'2026-12-02T18:00:00-03:00'", "ended: '9999-12-31T23:59'\n"),  # out of range
    ]
    metas = [
        read_session_meta(
            PurePosixPath(f"sessions/n{number}.md"), NOTE.format(started=started, ended=ended)
        )
        for number, (started, ended) in enumerate(notes)
    ]

    assert all(meta is not None for meta in metas)
    assert week_figures([meta for meta in metas if meta is not None], TODAY) == (7, 55)


# ---------------------------------------------------------------- audit: exercises


def test_exercise_stats_add_up_every_existing_file() -> None:
    other = "exercises/articles.md"
    items = [
        _item(EXISTING, 1, "right"),
        _item(EXISTING, 2, None),
        _item(other, 1, "right"),
        _item(other, 2, "right"),
        _item(other, 3, "wrong"),
        _item(other, 4, None),
    ]

    assert exercise_stats(iter(items), [EXISTING, other]) == (4, 3, 2)


def test_every_item_wrong_is_judged_with_none_right() -> None:
    items = [_item(EXISTING, 1, "wrong"), _item(EXISTING, 2, "wrong")]

    assert exercise_stats(items, {EXISTING}) == (2, 0, 0)
