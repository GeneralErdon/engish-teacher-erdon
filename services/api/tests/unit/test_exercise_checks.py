"""The verdict helpers the Notes pass and the check job share (spec "Exercises in reading mode":
"A verdict is never written twice"; "The note-taker: check jobs").

`filled` finds the items the learner filled in and that wait for a verdict, in every exercise
file or in one: those an exact match settles (case, spacing and final punctuation ignored) and
those the model must judge. `write_verdicts_guarded` writes a verdict under an item only while
the item still holds the answer that was judged and no verdict line follows it yet, whoever
wrote that line; it reports what it actually wrote. `with_verdicts` records those in
`state.json`, never over a verdict already there. They work on a real folder in a temp dir.
"""

from collections.abc import Callable
from datetime import date
from pathlib import Path, PurePosixPath
from typing import Literal

import pytest

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.notebook.exercises import (
    ExerciseItem,
    ExerciseSet,
    FilledItem,
    Verdict,
    append_set,
    write_verdicts,
)
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    NotebookState,
    QueuedRequest,
)
from vt_api.ports.notebook import FileText, Stamp
from vt_api.services.exercise_checks import filled, with_verdicts, write_verdicts_guarded

EARLIER = date(2026, 11, 25)

PAST_KEY = "past-simple-irregular"
PAST_FILE = PurePosixPath(f"exercises/{PAST_KEY}.md")
PAST_SET = ExerciseSet(
    title="Pasado simple: verbos irregulares",
    items=[
        ExerciseItem(prompt="Yesterday I ____ (go) to the office.", answers=["went"]),
        ExerciseItem(prompt="Last summer we ____ (go) to the beach.", answers=["went"]),
        ExerciseItem(prompt="She ____ (buy) a new phone last week.", answers=["bought"]),
        ExerciseItem(prompt="They ____ (see) the film twice.", answers=["saw"]),
        ExerciseItem(prompt="I ____ (sleep) well last night.", answers=["slept"]),
    ],
)
WENT_BLANK = "1. Yesterday I ____ (go) to the office.\n"
WENT = "1. Yesterday I went (go) to the office.\n"
GOED_BLANK = "2. Last summer we ____ (go) to the beach.\n"
GOED = "2. Last summer we goed (go) to the beach.\n"
BOUGHT_BLANK = "3. She ____ (buy) a new phone last week.\n"
BOUGHT = "3. She Bought (buy) a new phone last week.\n"
"""Right, with a capital: an exact match all the same."""
SAW_BLANK = "4. They ____ (see) the film twice.\n"
SAW = "4. They saw (see) the film twice.\n"

PHRASAL_KEY = "phrasal-verbs"
PHRASAL_FILE = PurePosixPath(f"exercises/{PHRASAL_KEY}.md")
PHRASAL_SET = ExerciseSet(
    title="Phrasal verbs",
    items=[
        ExerciseItem(prompt="Can you ____ the music down?", answers=["turn"]),
        ExerciseItem(prompt="I ____ up at seven every day.", answers=["get"]),
        ExerciseItem(prompt="She ____ after her little brother.", answers=["looks"]),
        ExerciseItem(prompt="We ran ____ of milk.", answers=["out"]),
        ExerciseItem(prompt="Don't give ____ now!", answers=["up"]),
    ],
)
TURN = ("1. Can you ____ the music down?\n", "1. Can you turn the music down?\n")
WAKE = ("2. I ____ up at seven every day.\n", "2. I wake up at seven every day.\n")

GO_WHY = "irregular past of go"
GET_WHY = "to get up: to leave your bed"


def _past() -> tuple[str, list[ExerciseItemRecord]]:
    """Items 1 and 3 right (exact matches), item 2 wrong, items 4 and 5 blank."""
    text, records = append_set(None, key=PAST_KEY, exercises=PAST_SET, set_number=1, today=EARLIER)
    filled_in = text.replace(WENT_BLANK, WENT).replace(GOED_BLANK, GOED)
    return filled_in.replace(BOUGHT_BLANK, BOUGHT), records


def _phrasal() -> tuple[str, list[ExerciseItemRecord]]:
    """Item 1 right (an exact match), item 2 wrong, the rest blank."""
    text, records = append_set(
        None, key=PHRASAL_KEY, exercises=PHRASAL_SET, set_number=1, today=EARLIER
    )
    return text.replace(*TURN).replace(*WAKE), records


def _right(record: ExerciseItemRecord, answer: str) -> tuple[FilledItem, Verdict]:
    return FilledItem(record, answer), Verdict(record.id, correct=True, explanation="")


def _wrong(record: ExerciseItemRecord, answer: str, why: str) -> tuple[FilledItem, Verdict]:
    return FilledItem(record, answer), Verdict(record.id, correct=False, explanation=why)


@pytest.fixture
def store(tmp_path: Path) -> LocalFolderStore:
    return LocalFolderStore(tmp_path)


async def _text(store: LocalFolderStore, path: PurePosixPath) -> str | None:
    read = await store.read(path)
    return read.text if read is not None else None


class CountingReads(LocalFolderStore):
    """The local folder, remembering every path read."""

    def __init__(self, root: Path) -> None:
        super().__init__(root)
        self.reads: list[PurePosixPath] = []

    async def read(self, path: PurePosixPath) -> FileText | None:
        self.reads.append(path)
        return await super().read(path)


class SavedBeforeWrites(LocalFolderStore):
    """The learner's editor saves `edit(text)` to `path` right before the next `times` guarded
    writes of it: each write finds the file changed since it was read."""

    def __init__(
        self, root: Path, path: PurePosixPath, edit: Callable[[str], str], times: int
    ) -> None:
        super().__init__(root)
        self._path = path
        self._edit = edit
        self.left = times

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        if path == self._path and self.left > 0:
            self.left -= 1
            current = await super().read(path)
            assert current is not None
            await super().write(path, self._edit(current.text))
        return await super().write_if_unchanged(path, text, expected)


# ---------------------------------------------------------------- filled


async def test_filled_splits_exact_matches_from_items_to_judge(store: LocalFolderStore) -> None:
    past, past_records = _past()
    phrasal, phrasal_records = _phrasal()
    await store.write(PAST_FILE, past)
    await store.write(PHRASAL_FILE, phrasal)
    state = NotebookState(items=[*past_records, *phrasal_records])

    to_judge, exact = await filled(store, state)

    assert to_judge == [
        FilledItem(past_records[1], "goed"),
        FilledItem(phrasal_records[1], "wake"),
    ]
    assert exact == [
        _right(past_records[0], "went"),
        _right(past_records[2], "Bought"),
        _right(phrasal_records[0], "turn"),
    ]


async def test_filled_for_one_path_reads_only_that_file(tmp_path: Path) -> None:
    """A check is for one file: the others are not read (a large folder has many)."""
    store = CountingReads(tmp_path)
    past, past_records = _past()
    phrasal, phrasal_records = _phrasal()
    await store.write(PAST_FILE, past)
    await store.write(PHRASAL_FILE, phrasal)
    state = NotebookState(items=[*past_records, *phrasal_records])

    to_judge, exact = await filled(store, state, path=PHRASAL_FILE)

    assert to_judge == [FilledItem(phrasal_records[1], "wake")]
    assert exact == [_right(phrasal_records[0], "turn")]
    assert PAST_FILE not in store.reads


async def test_filled_skips_what_is_judged_blank_or_gone(store: LocalFolderStore) -> None:
    """Item 1 is recorded as judged; item 4 is followed by a verdict line the learner wrote
    (state.json never heard of it); item 5 is blank; the phrasal verbs file was deleted."""
    past, past_records = _past()
    past = past.replace(SAW_BLANK, f"{SAW}   ✓\n")
    await store.write(PAST_FILE, past)
    _, phrasal_records = _phrasal()
    records = [
        past_records[0].model_copy(update={"verdict": "right"}),
        *past_records[1:],
        *phrasal_records,
    ]

    to_judge, exact = await filled(store, NotebookState(items=records))

    assert to_judge == [FilledItem(past_records[1], "goed")]
    assert exact == [_right(past_records[2], "Bought")]


async def test_filled_with_nothing_recorded(store: LocalFolderStore) -> None:
    past, _ = _past()
    await store.write(PAST_FILE, past)  # a file state.json does not know: not the agent's

    assert await filled(store, NotebookState()) == ([], [])
    assert await filled(store, NotebookState(), path=PAST_FILE) == ([], [])


# ---------------------------------------------------------------- write_verdicts_guarded


async def test_write_verdicts_guarded_writes_each_verdict_and_reports_it(
    store: LocalFolderStore,
) -> None:
    past, past_records = _past()
    phrasal, phrasal_records = _phrasal()
    await store.write(PAST_FILE, past)
    await store.write(PHRASAL_FILE, phrasal)
    on_past = [_right(past_records[0], "went"), _wrong(past_records[1], "goed", GO_WHY)]
    on_phrasal = [_wrong(phrasal_records[1], "wake", GET_WHY)]

    judged = await write_verdicts_guarded(store, [*on_past, *on_phrasal])

    assert judged == {
        past_records[0].id: "right",
        past_records[1].id: "wrong",
        phrasal_records[1].id: "wrong",
    }
    assert await _text(store, PAST_FILE) == write_verdicts(past, on_past)
    assert f"{WENT}   ✓\n" in write_verdicts(past, on_past)
    assert f"{GOED}   ✗ went: {GO_WHY}\n" in write_verdicts(past, on_past)
    assert await _text(store, PHRASAL_FILE) == write_verdicts(phrasal, on_phrasal)


async def test_write_verdicts_guarded_with_nothing_to_write(store: LocalFolderStore) -> None:
    past, _ = _past()
    await store.write(PAST_FILE, past)

    assert await write_verdicts_guarded(store, []) == {}
    assert await _text(store, PAST_FILE) == past


@pytest.mark.parametrize("now_reads", ["went", "____"], ids=["corrected", "cleared"])
async def test_an_answer_changed_since_it_was_judged_gets_no_verdict(
    store: LocalFolderStore, now_reads: str
) -> None:
    """The learner fixed (or cleared) item 2 while the model judged "goed": that verdict no
    longer applies, so it is neither written nor reported (a reported verdict is recorded, and a
    recorded item is never checked again)."""
    past, records = _past()
    changed = past.replace(GOED, f"2. Last summer we {now_reads} (go) to the beach.\n")
    await store.write(PAST_FILE, changed)
    went = _right(records[0], "went")

    judged = await write_verdicts_guarded(store, [went, _wrong(records[1], "goed", GO_WHY)])

    assert judged == {records[0].id: "right"}
    assert await _text(store, PAST_FILE) == write_verdicts(changed, [went])


async def test_a_verdict_is_never_written_twice(store: LocalFolderStore) -> None:
    """The same verdicts again (a check job, then a Notes pass that judged the same answers):
    the items are followed by a verdict line now, so nothing is written or reported."""
    past, records = _past()
    await store.write(PAST_FILE, past)
    verdicts = [_right(records[0], "went"), _wrong(records[1], "goed", GO_WHY)]
    await write_verdicts_guarded(store, verdicts)
    once = await _text(store, PAST_FILE)

    again = await write_verdicts_guarded(store, verdicts)

    assert again == {}
    assert await _text(store, PAST_FILE) == once


async def test_a_verdict_line_written_by_hand_counts(store: LocalFolderStore) -> None:
    past, records = _past()
    by_hand = past.replace(GOED, f"{GOED}   ✗ went: I knew it\n")
    await store.write(PAST_FILE, by_hand)
    went = _right(records[0], "went")

    judged = await write_verdicts_guarded(store, [went, _wrong(records[1], "goed", GO_WHY)])

    assert judged == {records[0].id: "right"}
    text = await _text(store, PAST_FILE)
    assert text == write_verdicts(by_hand, [went])
    assert text is not None
    assert text.count("✗") == 1


async def test_a_deleted_file_gets_no_verdicts_and_stays_deleted(
    store: LocalFolderStore,
) -> None:
    _, records = _past()

    judged = await write_verdicts_guarded(store, [_wrong(records[1], "goed", GO_WHY)])

    assert judged == {}
    assert await store.read(PAST_FILE) is None


async def test_an_edit_saved_between_read_and_write_is_kept(tmp_path: Path) -> None:
    """The learner saves the file between the helper's read and its write: it reads again and
    writes the verdicts into what the learner saved."""
    mine = "\nMy own note about the past.\n"
    store = SavedBeforeWrites(tmp_path, PAST_FILE, lambda text: text + mine, times=1)
    past, records = _past()
    await store.write(PAST_FILE, past)
    verdicts = [_right(records[0], "went"), _wrong(records[1], "goed", GO_WHY)]

    judged = await write_verdicts_guarded(store, verdicts)

    assert judged == {records[0].id: "right", records[1].id: "wrong"}
    assert await _text(store, PAST_FILE) == write_verdicts(past + mine, verdicts)


async def test_a_file_that_keeps_changing_gets_no_verdicts_and_reports_none(
    tmp_path: Path,
) -> None:
    """Saved again before every write (an editor or a sync tool): the helper gives up, and
    reports nothing it did not write."""
    store = SavedBeforeWrites(tmp_path, PAST_FILE, lambda text: text + "\n", times=10)
    past, records = _past()
    await store.write(PAST_FILE, past)

    judged = await write_verdicts_guarded(
        store, [_right(records[0], "went"), _wrong(records[1], "goed", GO_WHY)]
    )

    assert judged == {}
    text = await _text(store, PAST_FILE)
    assert text is not None
    assert text.rstrip("\n") == past.rstrip("\n")  # only the learner's saves
    assert "✓" not in text
    assert "✗" not in text


async def test_an_answer_changed_in_a_save_between_read_and_write_gets_no_verdict(
    tmp_path: Path,
) -> None:
    """The learner's save between the helper's read and its write changed item 2's answer: on
    the read after the conflict, the rule "still the answer judged" is applied again, so "goed"
    gets no verdict under the new answer and is not reported; item 1 is still written."""
    corrected = "2. Last summer we had gone (go) to the beach.\n"  # not the same size: a new stamp
    store = SavedBeforeWrites(
        tmp_path, PAST_FILE, lambda text: text.replace(GOED, corrected), times=1
    )
    past, records = _past()
    await store.write(PAST_FILE, past)
    went = _right(records[0], "went")

    judged = await write_verdicts_guarded(store, [went, _wrong(records[1], "goed", GO_WHY)])

    assert judged == {records[0].id: "right"}
    text = await _text(store, PAST_FILE)
    assert text == write_verdicts(past.replace(GOED, corrected), [went])
    assert text is not None
    assert "✗" not in text


async def test_one_file_that_keeps_changing_does_not_stop_the_others(tmp_path: Path) -> None:
    """The past simple file is saved again before every write; the phrasal verbs file still
    gets its verdict, and only that one is reported."""
    store = SavedBeforeWrites(tmp_path, PAST_FILE, lambda text: text + "\n", times=10)
    past, past_records = _past()
    phrasal, phrasal_records = _phrasal()
    await store.write(PAST_FILE, past)
    await store.write(PHRASAL_FILE, phrasal)
    on_phrasal = [_wrong(phrasal_records[1], "wake", GET_WHY)]

    judged = await write_verdicts_guarded(
        store, [_wrong(past_records[1], "goed", GO_WHY), *on_phrasal]
    )

    assert judged == {phrasal_records[1].id: "wrong"}
    assert await _text(store, PHRASAL_FILE) == write_verdicts(phrasal, on_phrasal)
    text = await _text(store, PAST_FILE)
    assert text is not None
    assert "✗" not in text


# ---------------------------------------------------------------- with_verdicts


def _records() -> list[ExerciseItemRecord]:
    _, records = _past()
    return [records[0], records[1].model_copy(update={"verdict": "right"}), *records[2:]]


def test_with_verdicts_changes_only_items_still_unjudged() -> None:
    records = _records()
    state = NotebookState(
        created=[CreatedFile(path=str(PAST_FILE), kind="exercises", key=PAST_KEY, created=EARLIER)],
        items=records,
        requests=[QueuedRequest(id="api-1", text="phrasal verbs exercises", source="api")],
        agent_focus="Irregular past forms.",
    )
    judged: dict[str, Literal["right", "wrong"]] = {
        records[0].id: "wrong",
        records[1].id: "wrong",  # judged meanwhile by someone else: kept as it is
        records[2].id: "right",
        "nope/1/1": "right",  # not an item of this folder
    }

    changed = with_verdicts(state, judged)

    assert [item.verdict for item in changed.items] == ["wrong", "right", "right", None, None]
    assert changed.model_copy(update={"items": state.items}) == state  # nothing else changed
    assert [item.verdict for item in state.items] == [None, "right", None, None, None]


def test_with_no_verdicts_the_state_is_the_same() -> None:
    state = NotebookState(items=_records())

    assert with_verdicts(state, {}) == state
