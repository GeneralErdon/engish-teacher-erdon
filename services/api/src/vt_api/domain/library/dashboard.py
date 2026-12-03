"""The progress panel's figures, computed from the folder alone, never stored.

A session's day is the calendar day of its own `started` (in the offset it was written with):
the learner practised on the day their clock showed.
"""

from collections.abc import Collection, Iterable
from datetime import date, timedelta

from vt_api.domain.notebook.session import SessionMeta
from vt_api.domain.notebook.state import ExerciseItemRecord


def streak(days: Collection[date], today: date) -> tuple[int, bool]:
    """Consecutive days with a session, ending today or yesterday (still alive: practising today
    keeps it), and whether today is one of them."""
    practised_today = today in days
    day = today if practised_today else today - timedelta(days=1)
    count = 0
    while day in days:
        count += 1
        day -= timedelta(days=1)
    return count, practised_today


def week_figures(metas: Iterable[SessionMeta], today: date) -> tuple[int, int]:
    """Sessions started since Monday, and their practice time in whole minutes. An `ended` that
    is missing, or earlier than `started`, adds no time: the session still counts."""
    monday = today - timedelta(days=today.weekday())
    sessions = 0
    seconds = 0
    for meta in metas:
        if not monday <= meta.started.date() <= today:
            continue
        sessions += 1
        if meta.ended is not None and meta.ended > meta.started:
            seconds += int((meta.ended - meta.started).total_seconds())
    return sessions, seconds // 60


def exercise_stats(
    items: Iterable[ExerciseItemRecord], existing: Collection[str]
) -> tuple[int, int, int]:
    """Judged, right and still to do, among the recorded items of files that still exist."""
    judged = right = to_do = 0
    for item in items:
        if item.path not in existing:
            continue
        if item.verdict is None:
            to_do += 1
        else:
            judged += 1
            right += item.verdict == "right"
    return judged, right, to_do
