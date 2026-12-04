"""Exercises: sets appended to `exercises/<key>.md`, and the learner's filled-in answers checked
on the next Notes pass (spec: "Exercises").

Each item is located by its number within its set. An item the learner rewrote beyond
recognition is skipped, and one that already has a verdict is never checked again.
"""

import re
from datetime import date

import pytest
from pydantic import ValidationError

from vt_api.domain.notebook.exercises import (
    BLANK,
    ExerciseItem,
    ExerciseSet,
    FilledItem,
    Verdict,
    answer_matches,
    append_set,
    filled_items,
    write_verdicts,
)
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.state import ExerciseItemRecord

KEY = "past-simple-irregular"
PATH = "exercises/past-simple-irregular.md"
TODAY = date(2026, 12, 1)
LATER = date(2026, 12, 3)

ITEMS = [
    ExerciseItem(prompt="Yesterday I ____ (go) to the office.", answers=["went"]),
    ExerciseItem(prompt="Last summer we ____ (go) to the beach.", answers=["went"]),
    ExerciseItem(prompt="She ____ (buy) a new phone last week.", answers=["bought"]),
    ExerciseItem(prompt="They ____ (see) the film twice.", answers=["saw"]),
    ExerciseItem(
        prompt="I ____ (not / sleep) well last night.",
        answers=["didn't sleep", "did not sleep"],
    ),
]
SET = ExerciseSet(title="Past simple: irregular verbs", items=ITEMS)

ITEM_LINES = (
    "1. Yesterday I ____ (go) to the office.\n"
    "   > [!success]- Solution\n"
    "   > went\n"
    "2. Last summer we ____ (go) to the beach.\n"
    "   > [!success]- Solution\n"
    "   > went\n"
    "3. She ____ (buy) a new phone last week.\n"
    "   > [!success]- Solution\n"
    "   > bought\n"
    "4. They ____ (see) the film twice.\n"
    "   > [!success]- Solution\n"
    "   > saw\n"
    "5. I ____ (not / sleep) well last night.\n"
    "   > [!success]- Solution\n"
    "   > didn't sleep / did not sleep\n"
)
SET_1 = "\n## Set 1 · 2026-12-01\n\n" + ITEM_LINES
SET_2 = "\n## Set 2 · 2026-12-03\n\n" + ITEM_LINES

ITEM_1 = "1. Yesterday I ____ (go) to the office.\n"
ITEM_1_WENT = "1. Yesterday I went (go) to the office.\n"
ITEM_2 = "2. Last summer we ____ (go) to the beach.\n"
ITEM_2_GOED = "2. Last summer we goed (go) to the beach.\n"
ITEM_3 = "3. She ____ (buy) a new phone last week.\n"
ITEM_3_REWRITTEN = "3. She bought a new phone.\n"


def _record(set_number: int, number: int, verdict: str | None = None) -> ExerciseItemRecord:
    item = ITEMS[number - 1]
    return ExerciseItemRecord.model_validate(
        {
            "id": f"{KEY}/{set_number}/{number}",
            "path": PATH,
            "set": set_number,
            "number": number,
            "prompt": item.prompt,
            "answers": item.answers,
            "verdict": verdict,
        }
    )


def _first_set() -> tuple[str, list[ExerciseItemRecord]]:
    return append_set(None, key=KEY, exercises=SET, set_number=1, today=TODAY)


def _filled_in(text: str) -> str:
    """The learner answered item 1 (right) and item 2 (wrong), and rewrote item 3."""
    return (
        text.replace(ITEM_1, ITEM_1_WENT, 1)
        .replace(ITEM_2, ITEM_2_GOED, 1)
        .replace(ITEM_3, ITEM_3_REWRITTEN, 1)
    )


def test_blank_is_four_underscores() -> None:
    assert BLANK == "____"


# ---------------------------------------------------------------- the set the model returns


@pytest.mark.parametrize(
    "prompt",
    [
        "Yesterday I went to the office.",  # no blank
        "Yesterday I ____ to the ____.",  # two blanks
    ],
)
def test_exercise_set_requires_one_blank(prompt: str) -> None:
    with pytest.raises(ValidationError):
        ExerciseItem(prompt=prompt, answers=["went"])
    with pytest.raises(ValidationError):
        ExerciseSet.model_validate(
            {
                "title": "Past simple",
                "items": [item.model_dump() for item in ITEMS[:4]]
                + [{"prompt": prompt, "answers": ["went"]}],
            }
        )


@pytest.mark.parametrize("count", [4, 11])
def test_exercise_set_has_5_to_10_items(count: int) -> None:
    items = [ExerciseItem(prompt=f"Item {i}: I ____ (go).", answers=["went"]) for i in range(count)]

    with pytest.raises(ValidationError):
        ExerciseSet(title="Past simple", items=items)


@pytest.mark.parametrize("count", [5, 10])
def test_exercise_set_of_5_or_10_items_is_valid(count: int) -> None:
    items = [ExerciseItem(prompt=f"Item {i}: I ____ (go).", answers=["went"]) for i in range(count)]

    assert len(ExerciseSet(title="Past simple", items=items).items) == count


def test_exercise_item_needs_an_answer() -> None:
    with pytest.raises(ValidationError):
        ExerciseItem(prompt="Yesterday I ____ (go) to the office.", answers=[])

    item = ExerciseItem(prompt="Yesterday I ____ (go).", answers=["went"], hint="go → went")
    assert item.hint == "go → went"


# ---------------------------------------------------------------- writing a set


def test_append_set_and_records() -> None:
    text, records = _first_set()

    meta, body = split_front_matter(text)
    assert list(meta) == ["type", "key", "title", "created"]
    assert meta["type"] == "exercises"
    assert meta["key"] == KEY
    assert meta["title"] == "Past simple: irregular verbs"
    assert str(meta["created"]) == "2026-12-01"
    assert body.lstrip("\n").startswith("# Past simple: irregular verbs\n")
    assert body.endswith(SET_1)
    assert body.count("## Set ") == 1
    assert body.count("   > [!success]- Solution\n") == 5
    assert [record.id for record in records] == [f"{KEY}/1/{i}" for i in range(1, 6)]
    assert records == [_record(1, number) for number in range(1, 6)]

    second, more = append_set(text, key=KEY, exercises=SET, set_number=2, today=LATER)

    assert second == text + SET_2
    assert [record.id for record in more] == [f"{KEY}/2/{i}" for i in range(1, 6)]
    assert more == [_record(2, number) for number in range(1, 6)]


def test_append_set_records_are_unanswered() -> None:
    _, records = _first_set()

    assert all(record.verdict is None for record in records)
    assert all(record.path == PATH for record in records)
    assert records[4].answers == ["didn't sleep", "did not sleep"]


def test_append_set_appends_to_a_learners_file() -> None:
    # A file the learner made (or edited) keeps every byte; the set goes at the end.
    learners = "---\ntype: exercises\nmine: true\n---\n\n# My verbs\n\nNotes of my own.\n"

    text, _ = append_set(learners, key=KEY, exercises=SET, set_number=3, today=TODAY)

    assert text == learners + "\n## Set 3 · 2026-12-01\n\n" + ITEM_LINES


def test_append_set_keeps_model_text_out_of_the_yaml() -> None:
    hostile = ExerciseSet(title="Verbs\n---\ntype: guide\nevil: true", items=ITEMS)

    text, _ = append_set(None, key=KEY, exercises=hostile, set_number=1, today=TODAY)

    meta, _ = split_front_matter(text)
    assert meta["type"] == "exercises"
    assert meta["title"] == "Verbs\n---\ntype: guide\nevil: true"
    assert "evil" not in meta


# ---------------------------------------------------------------- checking answers


@pytest.mark.parametrize(
    ("answer", "accepted"),
    [
        (" Went. ", ["went"]),
        ("went", ["Went."]),
        ("WENT!", ["went"]),
        ("went?", ["went"]),
        ("went . ", ["went"]),
        ("  didn't   sleep ", ["didn't sleep", "did not sleep"]),
        ("Did not\tsleep", ["didn't sleep", "did not sleep"]),
        ("STRASSE", ["straße"]),  # casefold, not lower
    ],
)
def test_answer_matches_normalises(answer: str, accepted: list[str]) -> None:
    assert answer_matches(answer, accepted)


@pytest.mark.parametrize(
    ("answer", "accepted"),
    [
        ("go", ["went"]),
        ("goed", ["went"]),
        ("wen t", ["went"]),
        ("went home", ["went"]),
    ],
)
def test_answer_matches_rejects_other_answers(answer: str, accepted: list[str]) -> None:
    assert not answer_matches(answer, accepted)


def test_filled_items_and_verdicts() -> None:
    text, records = _first_set()
    filled_text = _filled_in(text)

    filled = filled_items(filled_text, records)

    assert filled == [FilledItem(records[0], "went"), FilledItem(records[1], "goed")]

    written = write_verdicts(
        filled_text,
        [
            (filled[0], Verdict(records[0].id, correct=True, explanation="Irregular past of go.")),
            (filled[1], Verdict(records[1].id, correct=False, explanation="irregular past of go")),
        ],
    )

    assert written == filled_text.replace(ITEM_1_WENT, ITEM_1_WENT + "   ✓\n", 1).replace(
        ITEM_2_GOED, ITEM_2_GOED + "   ✗ went: irregular past of go\n", 1
    )
    assert "1. Yesterday I went (go) to the office.\n   ✓\n   > [!success]- Solution\n" in written
    assert (
        "2. Last summer we goed (go) to the beach.\n"
        "   ✗ went: irregular past of go\n"
        "   > [!success]- Solution\n"
    ) in written


def test_filled_items_of_an_untouched_set_is_empty() -> None:
    text, records = _first_set()

    assert filled_items(text, records) == []


def test_filled_items_skips_items_with_a_verdict() -> None:
    text, records = _first_set()
    checked = [records[0].model_copy(update={"verdict": "right"}), *records[1:]]

    assert filled_items(_filled_in(text), checked) == [FilledItem(records[1], "goed")]


def test_filled_items_finds_the_item_in_its_own_set() -> None:
    first, records_1 = _first_set()
    both, records_2 = append_set(first, key=KEY, exercises=SET, set_number=2, today=LATER)
    set_2 = both.index("## Set 2")
    # The learner answers item 1 of set 2 only; item 1 of set 1 still has its blank.
    filled_text = both[:set_2] + both[set_2:].replace(ITEM_1, ITEM_1_WENT, 1)

    filled = filled_items(filled_text, [*records_1, *records_2])

    assert filled == [FilledItem(records_2[0], "went")]

    written = write_verdicts(filled_text, [(filled[0], Verdict(records_2[0].id, True, ""))])

    assert written == both[:set_2] + both[set_2:].replace(ITEM_1, ITEM_1_WENT + "   ✓\n", 1)


def test_filled_items_skips_an_item_whose_set_is_gone() -> None:
    text, records = _first_set()
    no_heading = _filled_in(text).replace("## Set 1 · 2026-12-01\n", "", 1)

    assert filled_items(no_heading, records) == []


# ---------------------------------------------------------------- audit: what the model returns


def test_append_set_does_not_write_hints_yet() -> None:
    # Ruling: hints are accepted but not written, so an item's line stays the prompt alone.
    hinted = [ITEMS[0].model_copy(update={"hint": "go → went"}), *ITEMS[1:]]

    text, records = append_set(
        None, key=KEY, exercises=SET.model_copy(update={"items": hinted}), set_number=1, today=TODAY
    )

    assert "go → went" not in text
    assert text.endswith(SET_1)
    assert records[0].prompt == ITEMS[0].prompt


@pytest.mark.parametrize(
    "prompt",
    [
        "Yesterday I _____ (go) to the office.",  # five underscores, as models often write
        "Yesterday I ______ (go) to the office.",  # six
        "A: Where did you go yesterday?\nB: I ____ (go) to the office.",  # a two-line dialogue
        "Yesterday I ____ (go)\u2028to the office.",  # a line separator inside the JSON string
    ],
)
def test_every_item_a_set_accepts_can_be_checked(prompt: str) -> None:
    # Bug hunt: a prompt that passes validation but can never be checked leaves the learner's
    # answer without a verdict forever. Either the item is refused up front (the Material task
    # asks again) or, once written, the learner's filled-in blank is found.
    try:
        odd = ExerciseItem(prompt=prompt, answers=["went"])
    except ValidationError:
        return
    exercises = ExerciseSet(title="Past simple", items=[odd, *ITEMS[1:]])
    text, records = append_set(None, key=KEY, exercises=exercises, set_number=1, today=TODAY)

    filled_text = re.sub(r"_{4,}", "went", text, count=1)  # the learner fills in item 1

    filled = filled_items(filled_text, records)

    assert [(item.record.number, item.answer) for item in filled] == [(1, "went")]


# ---------------------------------------------------------------- audit: the learner's file


def test_filled_items_skips_a_line_with_another_beginning_or_end() -> None:
    text, records = _first_set()
    edited = text.replace(ITEM_1, "1. Today we really went (go) to the office.\n", 1).replace(
        ITEM_2, "2. Last summer we went (go) to the beach with friends.\n", 1
    )

    assert filled_items(edited, records) == []


def test_filled_items_skips_an_item_whose_hint_the_learner_removed() -> None:
    # Brief: the line must still start with the text before the blank and end with the text
    # after it; replacing "____ (go)" with "went" is not recognised.
    text, records = _first_set()

    assert filled_items(text.replace(ITEM_1, "1. Yesterday I went to the office.\n"), records) == []


def test_filled_items_tolerates_blank_lines_and_spacing() -> None:
    text, records = _first_set()
    edited = text.replace(ITEM_1, "\n\n1.  Yesterday I   went   (go) to the office.  \n\n", 1)

    filled = filled_items(edited, records)

    assert filled == [FilledItem(records[0], "went")]
    written = write_verdicts(edited, [(filled[0], Verdict(records[0].id, True, ""))])
    assert "1.  Yesterday I   went   (go) to the office.  \n   ✓\n\n" in written


def test_filled_items_and_verdicts_on_a_crlf_file() -> None:
    text, records = _first_set()
    crlf = _filled_in(text).replace("\n", "\r\n")

    filled = filled_items(crlf, records)

    assert filled == [FilledItem(records[0], "went"), FilledItem(records[1], "goed")]
    written = write_verdicts(
        crlf,
        [
            (filled[0], Verdict(records[0].id, True, "")),
            (filled[1], Verdict(records[1].id, False, "irregular past of go")),
        ],
    )
    lines = written.splitlines()
    one = lines.index(ITEM_1_WENT.rstrip("\n"))
    two = lines.index(ITEM_2_GOED.rstrip("\n"))
    assert lines[one + 1 : one + 3] == ["   ✓", "   > [!success]- Solution"]
    assert lines[two + 1 : two + 3] == [
        "   ✗ went: irregular past of go",
        "   > [!success]- Solution",
    ]
    assert len(lines) == len(crlf.splitlines()) + 2


def test_filled_items_follows_a_renamed_set_heading() -> None:
    text, records = _first_set()
    renamed = _filled_in(text).replace("## Set 1 · 2026-12-01", "## Set 1 — past tense, done!")

    assert filled_items(renamed, records) == [
        FilledItem(records[0], "went"),
        FilledItem(records[1], "goed"),
    ]


def test_set_1_is_not_set_10() -> None:
    # Only item 1 of set 10 is answered; set 1's item 1 still has its blank. The verdict goes
    # under set 10's item, never under set 1's.
    first, records_1 = _first_set()
    both, records_10 = append_set(first, key=KEY, exercises=SET, set_number=10, today=LATER)
    at = both.index("## Set 10")
    filled_text = both[:at] + both[at:].replace(ITEM_1, ITEM_1_WENT, 1)

    filled = filled_items(filled_text, [*records_1, *records_10])

    assert filled == [FilledItem(records_10[0], "went")]
    written = write_verdicts(filled_text, [(filled[0], Verdict(records_10[0].id, True, ""))])
    assert written == both[:at] + both[at:].replace(ITEM_1, ITEM_1_WENT + "   ✓\n", 1)


def test_verdicts_land_in_their_own_set_even_when_the_learner_moved_the_sets() -> None:
    first, records_1 = _first_set()
    both, records_2 = append_set(first, key=KEY, exercises=SET, set_number=2, today=LATER)
    at = both.index("\n## Set 2")
    head, set_1, set_2 = (
        both[: both.index("\n## Set 1")],
        both[both.index("\n## Set 1") : at],
        both[at:],
    )
    # The learner moved set 2 above set 1, answered item 1 right in set 1 and wrong in set 2.
    moved = head + set_2.replace(ITEM_1, "1. Yesterday I goed (go) to the office.\n", 1)
    moved += set_1.replace(ITEM_1, ITEM_1_WENT, 1)

    filled = filled_items(moved, [*records_1, *records_2])

    assert filled == [FilledItem(records_1[0], "went"), FilledItem(records_2[0], "goed")]
    written = write_verdicts(
        moved,
        [
            (filled[0], Verdict(records_1[0].id, True, "")),
            (filled[1], Verdict(records_2[0].id, False, "irregular past of go")),
        ],
    )
    assert written == head + set_2.replace(
        ITEM_1, "1. Yesterday I goed (go) to the office.\n   ✗ went: irregular past of go\n", 1
    ) + set_1.replace(ITEM_1, ITEM_1_WENT + "   ✓\n", 1)


def test_two_lines_with_the_same_number_use_the_first() -> None:
    # The learner duplicated item 1's line. The first line with the number is the item: its
    # answer is read and its verdict goes under it, never under the copy.
    text, records = _first_set()
    answered_first = text.replace(ITEM_1, ITEM_1_WENT + ITEM_1, 1)

    filled = filled_items(answered_first, records)

    assert filled == [FilledItem(records[0], "went")]
    written = write_verdicts(answered_first, [(filled[0], Verdict(records[0].id, True, ""))])
    assert ITEM_1_WENT + "   ✓\n" + ITEM_1 in written

    answered_copy = text.replace(ITEM_1, ITEM_1 + ITEM_1_WENT, 1)

    assert filled_items(answered_copy, records) == []


def test_write_verdicts_skips_an_item_it_cannot_find() -> None:
    text, records = _first_set()
    filled = filled_items(_filled_in(text), records)
    # Between reading and writing, the learner deleted the set's heading.
    no_heading = _filled_in(text).replace("## Set 1 · 2026-12-01\n", "", 1)

    written = write_verdicts(no_heading, [(filled[0], Verdict(records[0].id, True, ""))])

    assert written == no_heading


def test_write_verdicts_on_a_last_line_without_a_newline() -> None:
    text, records = _first_set()
    # The learner deleted item 5's callout and the final newline, then answered it.
    last = text.removesuffix(
        "5. I ____ (not / sleep) well last night.\n"
        "   > [!success]- Solution\n"
        "   > didn't sleep / did not sleep\n"
    )
    last += "5. I didn't sleep (not / sleep) well last night."

    filled = filled_items(last, records)

    assert filled == [FilledItem(records[4], "didn't sleep")]
    written = write_verdicts(last, [(filled[0], Verdict(records[4].id, True, ""))])
    assert written == last + "\n   ✓\n"


def test_write_verdicts_keeps_a_multi_line_explanation_on_one_line() -> None:
    # Bug hunt: the brief puts the verdict on one line. A model's explanation with a line break
    # would spill a second line into the list; here that line starts with "2. ", so it is taken
    # for item 2 and the real item 2 can never be checked.
    text, records = _first_set()
    answered = text.replace(ITEM_1, "1. Yesterday I goed (go) to the office.\n", 1)
    filled = filled_items(answered, records)
    explanation = "Go is irregular.\n2. Its past is went."

    written = write_verdicts(answered, [(filled[0], Verdict(records[0].id, False, explanation))])

    lines = written.splitlines()
    assert len(lines) == len(answered.splitlines()) + 1
    at = lines.index("1. Yesterday I goed (go) to the office.")
    assert lines[at + 1].startswith("   ✗ went: Go is irregular.")
    assert lines[at + 2] == "   > [!success]- Solution"
    later = written.replace(ITEM_2, ITEM_2_GOED, 1)
    assert filled_items(later, records[1:]) == [FilledItem(records[1], "goed")]


def test_filled_items_and_verdicts_with_spanish_answers() -> None:
    items = [
        ExerciseItem(prompt="Ayer yo ____ (ir) al cine.", answers=["fui"]),
        ExerciseItem(prompt="Él ____ (tener) razón.", answers=["tuvo"]),
        ExerciseItem(prompt="¿Dónde ____ (estar) vosotros?", answers=["estuvisteis"]),
        ExerciseItem(prompt="Nosotros ____ (ser) amigos.", answers=["fuimos"]),
        ExerciseItem(prompt="Tú ____ (hacer) eso.", answers=["hiciste"]),
    ]
    spanish = ExerciseSet(title="Pretérito indefinido: verbos irregulares", items=items)
    text, records = append_set(None, key="preterito", exercises=spanish, set_number=1, today=TODAY)
    edited = (
        text.replace("Ayer yo ____", "Ayer yo fuí", 1)
        .replace("Él ____", "Él  TUVO ", 1)
        .replace("¿Dónde ____", "¿Dónde estuvisteis", 1)
    )

    filled = filled_items(edited, records)

    assert [(item.record.number, item.answer) for item in filled] == [
        (1, "fuí"),
        (2, "TUVO"),
        (3, "estuvisteis"),
    ]
    assert not answer_matches("fuí", records[0].answers)
    assert answer_matches("TUVO", records[1].answers)
    written = write_verdicts(
        edited, [(filled[0], Verdict(records[0].id, False, "«fui» no lleva tilde."))]
    )
    assert (
        "1. Ayer yo fuí (ir) al cine.\n   ✗ fui: «fui» no lleva tilde.\n   > [!success]" in written
    )


@pytest.mark.parametrize(
    ("answer", "accepted"),
    [
        ("FUÍ", ["fuí"]),
        ("\u00a0went\u00a0", ["went"]),  # no-break spaces around the answer
        ("did\u00a0not sleep!", ["did not sleep"]),
    ],
)
def test_answer_matches_unicode(answer: str, accepted: list[str]) -> None:
    assert answer_matches(answer, accepted)


# ---------------------------------------------------------------- the library: never judged twice


def test_an_item_followed_by_a_verdict_is_not_filled_again() -> None:
    # Library spec: "An item whose next line is already a verdict counts as judged, whoever
    # wrote it", so a check job and a Notes pass near each other never duplicate a line. The
    # records still say "no verdict": the writer that judged them has not saved state.json yet.
    text, records = _first_set()
    filled_text = _filled_in(text)
    filled = filled_items(filled_text, records)
    written = write_verdicts(
        filled_text,
        [
            (filled[0], Verdict(records[0].id, correct=True, explanation="")),
            (filled[1], Verdict(records[1].id, correct=False, explanation="irregular past")),
        ],
    )

    assert all(record.verdict is None for record in records)
    assert filled_items(written, records) == []
    assert filled_items(written.replace("\n", "\r\n"), records) == []


def test_only_the_judged_item_is_skipped() -> None:
    text, records = _first_set()
    answered = text.replace(ITEM_1, ITEM_1_WENT, 1)
    [first] = filled_items(answered, records)
    judged = write_verdicts(answered, [(first, Verdict(records[0].id, True, ""))])
    # The learner then answers item 2.
    later = judged.replace(ITEM_2, ITEM_2_GOED, 1)

    assert filled_items(later, records) == [FilledItem(records[1], "goed")]


@pytest.mark.parametrize(
    "verdict",
    ["✓", "   ✓", "\t✓ ", "      ✗ went: irregular past", "✗", "   ✓ right!"],
    ids=["bare", "indented", "tab", "wrong, deeper", "bare cross", "with text"],
)
def test_a_verdict_written_by_hand_counts_as_judged(verdict: str) -> None:
    # Whoever wrote it, by hand or in Obsidian, with any indentation.
    text, records = _first_set()
    edited = text.replace(ITEM_1, ITEM_1_WENT + verdict + "\n", 1)

    assert filled_items(edited, records) == []


def test_a_verdict_further_down_does_not_count() -> None:
    # Only the line right after the item: here the next line is its solution callout, and
    # item 2's own blank is untouched.
    text, records = _first_set()
    answered = text.replace(ITEM_1, ITEM_1_WENT, 1).replace(ITEM_2, ITEM_2 + "   ✓\n", 1)

    assert filled_items(answered, records) == [FilledItem(records[0], "went")]


@pytest.mark.parametrize(
    "verdict", ["   ✓", "   ✗ didn't sleep: irregular past"], ids=["right", "wrong"]
)
def test_a_verdict_on_the_last_line_without_a_newline_counts(verdict: str) -> None:
    # The file ends on the verdict line, with no final newline (an editor trimmed it).
    text, records = _first_set()
    last = text.removesuffix(
        "5. I ____ (not / sleep) well last night.\n"
        "   > [!success]- Solution\n"
        "   > didn't sleep / did not sleep\n"
    )
    last += "5. I didn't sleep (not / sleep) well last night.\n" + verdict

    assert filled_items(last, records) == []
    assert filled_items(last.replace("\n", "\r\n"), records) == []


def test_a_judged_item_is_not_filled_again_in_a_later_set() -> None:
    # Set 1's item 1 has a verdict; set 2's item 1 has the same prompt and none yet.
    first, records = _first_set()
    text, more = append_set(first, key=KEY, exercises=SET, set_number=2, today=LATER)
    set_1_judged = text.replace(ITEM_1, ITEM_1_WENT + "   ✓\n", 1)
    both = set_1_judged.replace(ITEM_1, ITEM_1_WENT, 1)  # the next one is set 2's

    assert filled_items(both, [*records, *more]) == [FilledItem(more[0], "went")]
