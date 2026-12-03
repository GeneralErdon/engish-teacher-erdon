"""The session note: the transcript the code writes when a conversation ends, and the keys the
Notes pass adds later (spec: "Session note").
"""

import os
import re
import time
from collections.abc import Iterator
from datetime import datetime, timedelta, timezone
from pathlib import PurePosixPath

import pytest

from vt_api.domain.notebook.frontmatter import join_front_matter, set_keys, split_front_matter
from vt_api.domain.notebook.session import (
    AGENT_KEYS,
    NoteCorrection,
    NoteMistake,
    SessionMeta,
    SessionRecord,
    Turn,
    read_session_meta,
    render_session_note,
    transcript_for_model,
)
from vt_contracts.ws import CorrectionItem

BUENOS_AIRES = timezone(timedelta(hours=-3))
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)
ENDED = datetime(2026, 12, 1, 15, 52, 40, tzinfo=BUENOS_AIRES)
MODEL = "Anthropic · claude-sonnet-4-5"
PATH = PurePosixPath("sessions/2026-12-01-1530.md")

GOED = CorrectionItem(
    original="goed", suggestion="went", kind="grammar", explanation="Irregular past: go → went."
)
A_INTERVIEW = CorrectionItem(
    original="a interview",
    suggestion="an interview",
    kind="grammar",
    explanation="*an* before a vowel sound.",
)

EXPECTED_BODY = (
    "\n## Conversation\n\n"
    "**You:** Yesterday I goed to a interview.\n\n"
    "> **Correction:** Yesterday I went to an interview.\n"
    "> - ~~goed~~ → **went**: Irregular past: go → went.\n"
    "> - ~~a interview~~ → **an interview**: *an* before a vowel sound.\n\n"
    "**Tutor:** That sounds exciting! How did it go?\n\n"
    "**You (voice):** It go very well, they ask me about\n\n"
    "**Tutor:** Tell me more about *(interrupted)*\n\n"
    "**You:** Sorry, I have to go\n\n"
)


def _record() -> SessionRecord:
    """A text turn with a correction (which arrives after the reply, as corrections run in
    parallel), a voice turn whose reply was interrupted, and a last turn with no reply."""
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "Yesterday I goed to a interview.", "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    record.correction("t1", "Yesterday I went to an interview.", [GOED, A_INTERVIEW])
    record.learner("t2", "It go very well, they ask me about", "voice")
    record.tutor("t2", "Tell me more about", interrupted=True)
    record.learner("t3", "Sorry, I have to go", "text")
    return record


def _as_datetime(value: object) -> datetime:
    """A front-matter date: a string in ISO 8601, or the datetime YAML reads from one unquoted."""
    if isinstance(value, datetime):
        return value
    assert isinstance(value, str)
    return datetime.fromisoformat(value)


# ---------------------------------------------------------------- the record


def test_record_keeps_turns_in_order_with_their_correction() -> None:
    record = _record()

    assert record.started == STARTED
    assert record.turns == (
        Turn(
            turn_id="t1",
            source="text",
            learner="Yesterday I goed to a interview.",
            tutor="That sounds exciting! How did it go?",
            interrupted=False,
            correction=NoteCorrection(
                corrected="Yesterday I went to an interview.", items=(GOED, A_INTERVIEW)
            ),
        ),
        Turn(
            turn_id="t2",
            source="voice",
            learner="It go very well, they ask me about",
            tutor="Tell me more about",
            interrupted=True,
        ),
        Turn(turn_id="t3", source="text", learner="Sorry, I have to go"),
    )


def test_a_new_record_has_no_turns() -> None:
    record = SessionRecord(started=STARTED, level="A2", conversation_model=MODEL)

    assert record.turns == ()


def test_agent_keys_are_exactly_the_notes_pass_keys() -> None:
    assert AGENT_KEYS == (
        "notes",
        "notes_attempts",
        "notes_error",
        "title",
        "summary",
        "topic",
        "mistakes",
        "vocabulary",
        "requests",
    )


# ---------------------------------------------------------------- rendering


def test_render_session_note_shape() -> None:
    text = render_session_note(_record(), ENDED)

    meta, body = split_front_matter(text)
    assert list(meta) == [
        "type",
        "started",
        "ended",
        "level",
        "conversation_model",
        "notes",
        "notes_attempts",
        "notes_error",
    ]
    assert meta["type"] == "session"
    assert meta["level"] == "B1"
    assert meta["conversation_model"] == MODEL
    assert meta["notes"] == "pending"
    assert meta["notes_attempts"] == 0
    assert meta["notes_error"] is None
    assert body == EXPECTED_BODY
    assert text.startswith("---\ntype: session\n")
    assert text.endswith("\nnotes_error: null\n---\n" + EXPECTED_BODY)


def test_render_writes_dates_in_iso_8601_with_their_offset() -> None:
    text = render_session_note(_record(), ENDED)

    meta, _ = split_front_matter(text)
    for key, expected in (("started", STARTED), ("ended", ENDED)):
        written = _as_datetime(meta[key])
        assert written == expected
        assert written.utcoffset() == timedelta(hours=-3)
    assert re.search(r"^started: '?2026-12-01T15:30:12-03:00'?$", text, re.MULTILINE)
    assert re.search(r"^ended: '?2026-12-01T15:52:40-03:00'?$", text, re.MULTILINE)


def test_render_without_a_reply_or_correction_has_only_the_learner_line() -> None:
    record = SessionRecord(started=STARTED, level="C1", conversation_model=MODEL)
    record.learner("t1", "Hello", "voice")

    _, body = split_front_matter(render_session_note(record, ENDED))

    assert body == "\n## Conversation\n\n**You (voice):** Hello\n\n"


def test_render_keeps_model_and_learner_text_out_of_the_yaml() -> None:
    record = SessionRecord(
        started=STARTED, level="B2", conversation_model="evil: true\n---\ntype: guide"
    )
    record.learner("t1", "---\ntype: guide\n---", "text")

    meta, body = split_front_matter(render_session_note(record, ENDED))

    assert meta["type"] == "session"
    assert meta["conversation_model"] == "evil: true\n---\ntype: guide"
    assert "evil" not in meta
    assert body.startswith("\n## Conversation\n\n**You:** ---\ntype: guide\n---")


# ---------------------------------------------------------------- reading it back


def test_read_session_meta_of_a_fresh_note() -> None:
    meta = read_session_meta(PATH, render_session_note(_record(), ENDED))

    assert meta == SessionMeta(
        path=PATH,
        started=STARTED,
        notes="pending",
        attempts=0,
        title=None,
        summary=None,
        mistakes=(),
        requests=(),
        ended=ENDED,
    )


def test_read_session_meta_reads_agent_keys() -> None:
    completed = set_keys(
        render_session_note(_record(), ENDED),
        {
            "notes": "done",
            "notes_attempts": 1,
            "notes_error": None,
            "title": "Practising a job interview",
            "summary": "Hablaste de una entrevista de trabajo.",
            "topic": "job-interview",
            "mistakes": [
                {
                    "key": "past-simple-irregular",
                    "label": "Irregular past simple",
                    "examples": ["I goed → I went", "they ask → they asked"],
                },
                {"key": "articles", "label": "Articles", "examples": ["a interview → an"]},
            ],
            "vocabulary": [
                {"term": "to be in charge of", "meaning": "ser responsable de", "example": "x"}
            ],
            "requests": ["ejercicios de phrasal verbs"],
        },
    )

    meta = read_session_meta(PATH, completed)

    assert meta is not None
    assert meta.path == PATH
    assert meta.started == STARTED
    assert meta.notes == "done"
    assert meta.attempts == 1
    assert meta.title == "Practising a job interview"
    assert meta.summary == "Hablaste de una entrevista de trabajo."
    assert meta.mistakes == (
        NoteMistake(
            key="past-simple-irregular",
            label="Irregular past simple",
            examples=("I goed → I went", "they ask → they asked"),
        ),
        NoteMistake(key="articles", label="Articles", examples=("a interview → an",)),
    )
    assert meta.requests == ("ejercicios de phrasal verbs",)


def test_read_session_meta_is_none_for_other_files() -> None:
    guide = join_front_matter({"type": "guide", "title": "Interviews"}, "\nBody\n")

    assert read_session_meta(PurePosixPath("guides/a/interviews.md"), guide) is None
    assert read_session_meta(PATH, "No front matter at all.\n") is None


def test_read_session_meta_is_none_when_the_front_matter_is_broken() -> None:
    broken = "---\ntype: session\nstarted: [2026-12-01}\n---\n\n## Conversation\n"

    assert read_session_meta(PATH, broken) is None


def test_read_session_meta_reads_unquoted_dates() -> None:
    # Obsidian's property editor (or the learner) may write the date unquoted: YAML then reads
    # a datetime instead of a string.
    text = (
        "---\n"
        "type: session\n"
        "started: 2026-12-01T15:30:12-03:00\n"
        "ended: 2026-12-01T15:52:40-03:00\n"
        "notes: pending\n"
        "notes_attempts: 0\n"
        "---\n"
    )

    meta = read_session_meta(PATH, text)

    assert meta is not None
    assert meta.started == STARTED


@pytest.mark.parametrize(
    "updates",
    [
        {"title": ["not", "a", "string"], "summary": {"a": 1}},
        {"mistakes": "past simple", "requests": {"a": "b"}},
        {"mistakes": 42, "requests": 7},
        {"notes_attempts": "many"},
        {"unknown_agent_key": [1, 2, 3]},
    ],
)
def test_read_session_meta_reads_badly_typed_keys_as_empty(updates: dict[str, object]) -> None:
    text = set_keys(render_session_note(_record(), ENDED), updates)

    meta = read_session_meta(PATH, text)

    assert meta is not None
    assert meta.title is None
    assert meta.summary is None
    assert meta.mistakes == ()
    assert meta.requests == ()
    assert meta.attempts == 0


# ---------------------------------------------------------------- the transcript for the model


def _long_body(size: int) -> str:
    body = "".join(f"**You:** line {i}\n\n" for i in range(size))
    assert len(body) >= size
    return body[:size]


def test_transcript_is_the_body_only() -> None:
    text = render_session_note(_record(), ENDED)

    assert transcript_for_model(text, 10_000) == EXPECTED_BODY


def test_transcript_at_the_budget_is_whole() -> None:
    body = _long_body(1_000)

    assert transcript_for_model(join_front_matter({"type": "session"}, body), 1_000) == body


@pytest.mark.parametrize(("budget", "half"), [(1_000, 500), (999, 499)])
def test_transcript_budget_keeps_both_ends(budget: int, half: int) -> None:
    body = _long_body(10_000)
    text = join_front_matter({"type": "session", "notes": "pending"}, body)

    result = transcript_for_model(text, budget)

    assert result == body[:half] + "\n\n[…]\n\n" + body[-half:]


# ---------------------------------------------------------------- audit: the record's edge cases


def test_replies_and_corrections_for_an_unknown_turn_are_dropped() -> None:
    record = _record()
    before = render_session_note(record, ENDED)

    record.tutor("t9", "A reply to nothing", interrupted=False)
    record.correction("t9", "A correction of nothing", [GOED])

    assert [turn.turn_id for turn in record.turns] == ["t1", "t2", "t3"]
    assert render_session_note(record, ENDED) == before


def test_a_correction_that_arrives_before_the_reply_renders_before_it() -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "I goed home.", "text")
    record.correction("t1", "I went home.", [GOED])
    record.tutor("t1", "Nice!", interrupted=False)

    _, body = split_front_matter(render_session_note(record, ENDED))

    assert body == (
        "\n## Conversation\n\n"
        "**You:** I goed home.\n\n"
        "> **Correction:** I went home.\n"
        "> - ~~goed~~ → **went**: Irregular past: go → went.\n\n"
        "**Tutor:** Nice!\n\n"
    )


def test_a_correction_with_nothing_to_fix_has_no_quote_block() -> None:
    # vt_contracts.ws.Correction: "`corrected == text` and no items: nothing to fix", and the
    # session sends one for every correct message. Task 8 passes every successful correction to
    # the record, so a correct sentence must not show up as "Correction: <the same sentence>".
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "I went home.", "text")
    record.tutor("t1", "Nice!", interrupted=False)
    record.correction("t1", "I went home.", [])

    _, body = split_front_matter(render_session_note(record, ENDED))

    assert body == "\n## Conversation\n\n**You:** I went home.\n\n**Tutor:** Nice!\n\n"


def test_an_interrupted_reply_with_no_text_has_no_tutor_line() -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "Hello", "voice")
    record.tutor("t1", "", interrupted=True)

    _, body = split_front_matter(render_session_note(record, ENDED))

    assert body == "\n## Conversation\n\n**You (voice):** Hello\n\n"


def test_a_record_with_no_turns_renders_only_the_heading() -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)

    _, body = split_front_matter(render_session_note(record, ENDED))

    assert body == "\n## Conversation\n\n"


# ---------------------------------------------------------------- audit: reading notes back


def _completed(updates: dict[str, object]) -> str:
    return set_keys(render_session_note(_record(), ENDED), updates)


def test_read_session_meta_skips_requests_that_are_not_strings() -> None:
    text = _completed({"requests": ["phrasal verbs", 1, None, {"text": "x"}, ["y"], "a poem"]})

    meta = read_session_meta(PATH, text)

    assert meta is not None
    assert meta.requests == ("phrasal verbs", "a poem")


def test_read_session_meta_keeps_what_it_can_of_each_mistake() -> None:
    mistakes = [
        {"key": "articles", "label": "Articles", "examples": ["a interview → an", 3, None]},
        {"label": "No key"},
        {"key": "", "label": "Empty key"},
        "past simple",
        {"key": "past-simple-irregular"},
        {"key": "prepositions", "label": 5, "examples": "in → on"},
    ]

    meta = read_session_meta(PATH, _completed({"mistakes": mistakes}))

    assert meta is not None
    assert meta.mistakes == (
        NoteMistake(key="articles", label="Articles", examples=("a interview → an",)),
        NoteMistake(key="past-simple-irregular", label="past-simple-irregular", examples=()),
        NoteMistake(key="prepositions", label="prepositions", examples=()),
    )


@pytest.mark.parametrize(
    ("updates", "notes", "attempts"),
    [
        ({"notes": "Done"}, "pending", 0),
        ({"notes": True}, "pending", 0),
        ({"notes": None}, "pending", 0),
        ({"notes_attempts": True}, "pending", 0),
        ({"notes_attempts": 2.5}, "pending", 0),
        ({"notes": "done", "notes_attempts": 3}, "done", 3),
    ],
)
def test_read_session_meta_reads_notes_and_attempts_strictly(
    updates: dict[str, object], notes: str, attempts: int
) -> None:
    meta = read_session_meta(PATH, _completed(updates))

    assert meta is not None
    assert meta.notes == notes
    assert meta.attempts == attempts


@pytest.mark.parametrize(
    "front_matter",
    [
        "",
        "type: session\n",
        "type: session\nstarted: yesterday\n",
        "type: session\nstarted: 42\n",
        "type: Session\nstarted: '2026-12-01T15:30:12-03:00'\n",
        "- type: session\n",
    ],
    ids=["empty", "no-start", "start-not-a-date", "start-a-number", "type-capitalised", "list"],
)
def test_read_session_meta_is_none_without_a_type_and_a_start(front_matter: str) -> None:
    assert read_session_meta(PATH, f"---\n{front_matter}---\n\n## Conversation\n") is None


def test_read_session_meta_reads_a_note_saved_with_crlf() -> None:
    text = render_session_note(_record(), ENDED).replace("\n", "\r\n")

    meta = read_session_meta(PATH, text)

    assert meta is not None
    assert meta.started == STARTED
    assert meta.notes == "pending"


# ---------------------------------------------------------------- audit: the transcript


def test_transcript_of_a_note_with_broken_front_matter_is_the_whole_text() -> None:
    broken = "---\ntitle: [a}\n---\n\n## Conversation\n\n**You:** Hi\n\n"

    assert transcript_for_model(broken, 10_000) == broken


def test_transcript_of_a_text_without_front_matter_is_the_whole_text() -> None:
    assert transcript_for_model("**You:** Hi\n", 10_000) == "**You:** Hi\n"


def test_transcript_with_a_budget_under_two_keeps_no_characters() -> None:
    # Brief: "keep its first and last `budget // 2` characters". With a budget of 1 that is none
    # of each: `body[-0:]` is the whole body, not the empty string.
    body = _long_body(100)

    result = transcript_for_model(join_front_matter({"type": "session"}, body), 1)

    assert result == "\n\n[…]\n\n"


# ---------------------------------------------------------------- audit: follow-up fixes


@pytest.fixture
def local_zone_minus_3() -> Iterator[None]:
    """The api's local time zone is UTC-3 for this test. A POSIX TZ string, so it needs no
    time zone database on the machine."""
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


def _note_started(value: str) -> str:
    return f"---\ntype: session\nstarted: {value}\nnotes: pending\n---\n\n## Conversation\n"


@pytest.mark.usefixtures("local_zone_minus_3")
@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ("2026-12-01T15:30:12", STARTED),
        ("'2026-12-01T15:30:12'", STARTED),
        ("2026-12-01 15:30:12", STARTED),
        ("'2026-12-01T15:30'", datetime(2026, 12, 1, 15, 30, tzinfo=BUENOS_AIRES)),
        ("2026-12-01", datetime(2026, 12, 1, tzinfo=BUENOS_AIRES)),
        ("'2026-12-01'", datetime(2026, 12, 1, tzinfo=BUENOS_AIRES)),
    ],
    ids=[
        "yaml-timestamp",
        "quoted",
        "space-separated",
        "no-seconds",
        "date-only",
        "quoted-date-only",
    ],
)
def test_read_session_meta_reads_a_start_without_an_offset_as_local_time(
    value: str, expected: datetime
) -> None:
    meta = read_session_meta(PATH, _note_started(value))

    assert meta is not None
    assert meta.started == expected
    assert meta.started.utcoffset() == timedelta(hours=-3)


@pytest.mark.usefixtures("local_zone_minus_3")
def test_start_times_with_and_without_an_offset_sort_together() -> None:
    by_hand = read_session_meta(PATH, _note_started("'2026-12-01T15:30'"))  # 18:30 UTC
    written = read_session_meta(PATH, _note_started("'2026-12-01T16:00:00+00:00'"))
    fresh = read_session_meta(PATH, render_session_note(_record(), ENDED))  # 18:30:12 UTC

    assert by_hand is not None
    assert written is not None
    assert fresh is not None
    assert sorted([fresh, by_hand, written], key=lambda meta: meta.started) == [
        written,
        by_hand,
        fresh,
    ]


@pytest.mark.usefixtures("local_zone_minus_3")
@pytest.mark.parametrize(
    "value",
    ["0001-01-01", "9999-12-31", "'0001-01-01T00:00:00'", "'9999-12-31T23:59'"],
)
def test_read_session_meta_is_none_for_a_start_out_of_range(value: str) -> None:
    # A hand-typed placeholder date: local time for it is out of `datetime`'s range, and
    # `.astimezone()` raises ValueError. One odd note must not break reading every session
    # (Task 5's key counts, Task 6's memory): it is not a readable session note.
    assert read_session_meta(PATH, _note_started(value)) is None


def test_render_drops_microseconds_from_both_times() -> None:
    record = SessionRecord(
        started=STARTED.replace(microsecond=345_678), level="B1", conversation_model=MODEL
    )
    record.learner("t1", "Hello", "text")

    text = render_session_note(record, ENDED.replace(microsecond=999_999))

    assert re.search(r"^started: '?2026-12-01T15:30:12-03:00'?$", text, re.MULTILINE)
    assert re.search(r"^ended: '?2026-12-01T15:52:40-03:00'?$", text, re.MULTILINE)
    meta = read_session_meta(PATH, text)
    assert meta is not None
    assert meta.started == STARTED


def test_a_correction_with_no_items_is_not_kept() -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "I went home.", "text")

    record.correction("t1", "I went home.", [])

    assert record.turns[0].correction is None


def test_an_empty_correction_does_not_erase_a_real_one() -> None:
    record = SessionRecord(started=STARTED, level="B1", conversation_model=MODEL)
    record.learner("t1", "I goed home.", "text")
    record.correction("t1", "I went home.", [GOED])

    record.correction("t1", "I goed home.", [])

    assert record.turns[0].correction == NoteCorrection(corrected="I went home.", items=(GOED,))


# ---------------------------------------------------------------- the library: when it ended


def _note_ended(line: str) -> str:
    return (
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\n"
        f"{line}notes: pending\n---\n\n## Conversation\n"
    )


def test_read_session_meta_reads_when_it_ended() -> None:
    # The panel's practice time is `ended - started` (library spec: "The panel and index").
    meta = read_session_meta(PATH, render_session_note(_record(), ENDED))

    assert meta is not None
    assert meta.ended is not None
    assert meta.ended == ENDED
    assert meta.ended.utcoffset() == timedelta(hours=-3)


@pytest.mark.parametrize(
    "line",
    ["ended: 2026-12-01T15:52:40-03:00\n", "ended: '2026-12-01T15:52:40-03:00'\n"],
    ids=["yaml-timestamp", "quoted"],
)
def test_read_session_meta_reads_an_end_written_either_way(line: str) -> None:
    meta = read_session_meta(PATH, _note_ended(line))

    assert meta is not None
    assert meta.ended == ENDED


def test_read_session_meta_without_an_end() -> None:
    meta = read_session_meta(PATH, _note_ended(""))

    assert meta is not None
    assert meta.started == STARTED
    assert meta.ended is None


@pytest.mark.parametrize(
    "line",
    [
        "ended: soon\n",
        "ended: 42\n",
        "ended: [2026-12-01]\n",
        "ended: null\n",
        "ended: ''\n",
        "ended: {at: '2026-12-01T15:52:40-03:00'}\n",
    ],
    ids=["text", "number", "list", "null", "empty", "mapping"],
)
def test_an_unreadable_end_is_none_and_the_note_still_reads(line: str) -> None:
    # A hand-edited `ended` must not make the session vanish from the panel: it counts, with
    # no practice time.
    meta = read_session_meta(PATH, _note_ended(line))

    assert meta is not None
    assert meta.started == STARTED
    assert meta.ended is None


def test_a_session_meta_has_no_end_unless_given() -> None:
    meta = SessionMeta(
        path=PATH,
        started=STARTED,
        notes="pending",
        attempts=0,
        title=None,
        summary=None,
    )

    assert meta.ended is None


@pytest.mark.usefixtures("local_zone_minus_3")
@pytest.mark.parametrize(
    ("line", "expected"),
    [
        ("ended: 2026-12-01T15:52:40\n", ENDED),
        ("ended: '2026-12-01T15:52:40'\n", ENDED),
        ("ended: 2026-12-01\n", datetime(2026, 12, 1, tzinfo=BUENOS_AIRES)),
    ],
    ids=["naive", "quoted naive", "date-only"],
)
def test_an_end_without_an_offset_is_local_time(line: str, expected: datetime) -> None:
    # The panel subtracts `started` from `ended`: a naive end against an aware start would raise
    # TypeError (Review Focus 4: the panel never answers 500).
    meta = read_session_meta(PATH, _note_ended(line))

    assert meta is not None
    assert meta.ended == expected
    assert meta.ended is not None
    assert meta.ended.utcoffset() == timedelta(hours=-3)
    assert meta.ended - meta.started == expected - STARTED


@pytest.mark.usefixtures("local_zone_minus_3")
@pytest.mark.parametrize("value", ["0001-01-01", "'9999-12-31T23:59'"])
def test_an_end_out_of_range_is_none_and_the_note_still_reads(value: str) -> None:
    # Unlike an out-of-range start, an odd end leaves the session counted, with no time.
    meta = read_session_meta(PATH, _note_ended(f"ended: {value}\n"))

    assert meta is not None
    assert meta.started == STARTED
    assert meta.ended is None
