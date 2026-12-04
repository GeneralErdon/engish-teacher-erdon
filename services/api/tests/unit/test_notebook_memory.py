"""The tutor's memory: a short block for the conversation's system prompt, built from the
learning folder (spec: "What the tutor remembers").

Up to 5 active goals, the focus, the 5 most recurring mistakes with their labels and session
counts, and the last session's summary; empty when there is nothing yet; capped at about 1,500
characters.
"""

from datetime import date

import pytest

from vt_api.domain.notebook.memory import MEMORY_MAX_CHARS, memory_block
from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import Goal, ProgressData

HEADER = "What you know about this learner from their learning folder:"
INTERVIEW = "Hold a 15-minute job interview in English"
RESTAURANT = "Order food in a restaurant"
FOCUS = "Irregular past forms when telling stories."
SUMMARY = "Hablaste de una entrevista de trabajo y contaste tu experiencia en ventas."

PROGRESS = ProgressData(
    goals=[
        Goal(id="g1", title=INTERVIEW, since=date(2026, 12, 1)),
        Goal(id="g2", title="Learn phrasal verbs", status="done"),
        Goal(id="g3", title="Read a novel in English", status="dropped"),
        Goal(id="g4", title=RESTAURANT),
    ],
    focus=FOCUS,
    advice=["Before each answer, think of the verb's past form first."],
)
COUNTS = [
    KeyCount(
        key="past-simple-irregular",
        label="Irregular past simple",
        sessions=4,
        examples=("I goed → I went",),
    ),
    KeyCount(key="articles", label="Articles", sessions=3, examples=()),
]


def test_memory_max_chars() -> None:
    assert MEMORY_MAX_CHARS == 1500


def test_memory_block_empty_and_capped() -> None:
    assert memory_block(None, [], None) == ""
    assert memory_block(ProgressData(), [], None) == ""
    assert memory_block(ProgressData(focus="", advice=[]), [], "") == ""

    summary = (SUMMARY + " ") * 40
    summary = summary[:3000]
    assert len(summary) == 3000

    block = memory_block(PROGRESS, COUNTS, summary)

    assert len(block) <= MEMORY_MAX_CHARS
    lines = block.splitlines()
    assert lines[0] == HEADER
    assert f"- Goals: {INTERVIEW}; {RESTAURANT}" in lines
    assert f"- Focus: {FOCUS}" in lines
    assert (
        "- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)" in lines
    )
    # The summary is shortened first: its line is still there, with the summary's start.
    assert lines[-1].startswith("- Last session: " + summary[:200])


def test_memory_block_lines() -> None:
    block = memory_block(PROGRESS, COUNTS, SUMMARY)

    assert block.splitlines() == [
        HEADER,
        f"- Goals: {INTERVIEW}; {RESTAURANT}",
        f"- Focus: {FOCUS}",
        "- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)",
        f"- Last session: {SUMMARY}",
    ]


def test_memory_block_omits_the_empty_lines() -> None:
    assert memory_block(None, [], SUMMARY).splitlines() == [
        HEADER,
        f"- Last session: {SUMMARY}",
    ]
    assert memory_block(ProgressData(focus=FOCUS), [], None).splitlines() == [
        HEADER,
        f"- Focus: {FOCUS}",
    ]
    assert memory_block(None, COUNTS, None).splitlines() == [
        HEADER,
        "- Recurring mistakes: Irregular past simple (4 sessions); Articles (3 sessions)",
    ]
    goals_only = ProgressData(goals=[Goal(id="g1", title=INTERVIEW)])
    assert memory_block(goals_only, [], None).splitlines() == [
        HEADER,
        f"- Goals: {INTERVIEW}",
    ]


def test_memory_block_keeps_up_to_five_goals_and_mistakes() -> None:
    progress = ProgressData(goals=[Goal(id=f"g{n}", title=f"Goal {n}") for n in range(1, 8)])
    counts = [
        KeyCount(key=f"key-{n}", label=f"Mistake {n}", sessions=10 - n, examples=())
        for n in range(1, 7)
    ]

    lines = memory_block(progress, counts, None).splitlines()

    assert lines == [
        HEADER,
        "- Goals: Goal 1; Goal 2; Goal 3; Goal 4; Goal 5",
        "- Recurring mistakes: Mistake 1 (9 sessions); Mistake 2 (8 sessions); "
        "Mistake 3 (7 sessions); Mistake 4 (6 sessions); Mistake 5 (5 sessions)",
    ]


def test_memory_block_skips_closed_goals() -> None:
    progress = ProgressData(
        goals=[
            Goal(id="g1", title="Learn phrasal verbs", status="done"),
            Goal(id="g2", title=INTERVIEW),
        ],
        focus=FOCUS,
    )

    lines = memory_block(progress, [], None).splitlines()

    assert lines == [HEADER, f"- Goals: {INTERVIEW}", f"- Focus: {FOCUS}"]


# ---------------------------------------------------------------- audit: rulings and the cap


LAST = "- Last session: "


def test_memory_block_lists_one_off_mistakes_in_the_singular() -> None:
    # Ruling: the 5 most frequent keys whatever their count, "1 session" in the singular.
    counts = [
        KeyCount(key="articles", label="Articles", sessions=2, examples=()),
        KeyCount(key="word-order", label="Word order", sessions=1, examples=()),
    ]

    assert memory_block(None, counts, None).splitlines() == [
        HEADER,
        "- Recurring mistakes: Articles (2 sessions); Word order (1 session)",
    ]


def test_memory_block_of_closed_goals_only_is_empty() -> None:
    progress = ProgressData(
        goals=[
            Goal(id="g1", title="Learn phrasal verbs", status="done"),
            Goal(id="g2", title=INTERVIEW, status="dropped"),
        ],
        advice=["Read aloud."],  # advice is not part of the memory
    )

    assert memory_block(progress, [], None) == ""
    assert memory_block(progress, [], "   \n ") == ""


def test_memory_block_shortened_summary_ends_with_an_ellipsis() -> None:
    summary = "x" * 3000

    block = memory_block(PROGRESS, COUNTS, summary)

    assert len(block) == MEMORY_MAX_CHARS
    last = block.splitlines()[-1]
    assert last.startswith(LAST)
    assert last.endswith("…")
    assert summary.startswith(last.removeprefix(LAST).removesuffix("…"))
    assert block.startswith(memory_block(PROGRESS, COUNTS, None) + "\n")


def _focus_leaving(room: int) -> ProgressData:
    """A focus long enough that `room` characters are left for the summary itself."""
    used = len(memory_block(ProgressData(focus="x"), [], None)) - 1  # without the focus text
    return ProgressData(focus="x" * (MEMORY_MAX_CHARS - used - 1 - len(LAST) - room))


@pytest.mark.parametrize("room", [0, 1])
def test_memory_block_drops_the_summary_when_nothing_of_it_fits(room: int) -> None:
    progress = _focus_leaving(room)
    without = memory_block(progress, [], None)

    block = memory_block(progress, [], "Hablaste de tu trabajo.")

    assert block == without
    assert LAST not in block
    assert len(block) <= MEMORY_MAX_CHARS


def test_memory_block_with_room_for_one_character_of_summary() -> None:
    block = memory_block(_focus_leaving(2), [], "Hablaste de tu trabajo.")

    assert len(block) == MEMORY_MAX_CHARS
    assert block.endswith(f"\n{LAST}H…")


def test_memory_block_over_the_cap_without_a_summary_keeps_the_goals_line() -> None:
    # A learner's very long focus: the block is still cut to the cap, goals first.
    goals = [Goal(id=f"g{n}", title=f"{n}" * 200) for n in range(1, 6)]
    progress = ProgressData(goals=goals, focus="f" * 2000)

    block = memory_block(progress, COUNTS, SUMMARY)

    assert len(block) <= MEMORY_MAX_CHARS
    lines = block.splitlines()
    assert lines[0] == HEADER
    assert lines[1] == "- Goals: " + "; ".join(goal.title for goal in goals)
