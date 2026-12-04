"""Exercise files: fill-in-the-blank sets appended over time, one file per mistake key or topic,
with the solutions folded in a callout. The learner fills in the blanks in the file itself; the
next pass finds what they wrote and puts a verdict under each item."""

import re
from collections.abc import Sequence
from dataclasses import dataclass
from datetime import date
from typing import Final

from pydantic import BaseModel, Field, field_validator

from vt_api.domain.notebook.frontmatter import join_front_matter
from vt_api.domain.notebook.paths import exercises_path
from vt_api.domain.notebook.state import ExerciseItemRecord

BLANK: Final = "____"
VERDICT_RIGHT: Final = "✓"
VERDICT_WRONG: Final = "✗"
_BLANKS: Final = re.compile(r"_{3,}")


class ExerciseItem(BaseModel):
    prompt: str
    answers: list[str] = Field(min_length=1)
    hint: str | None = None
    """Accepted from the model; not written into the file yet."""

    @field_validator("prompt")
    @classmethod
    def _one_blank(cls, prompt: str) -> str:
        # One line (an item is found by its line), and any run of underscores is the blank:
        # models often write five or six.
        prompt = _BLANKS.sub(BLANK, " ".join(prompt.split()))
        if prompt.count(BLANK) != 1:
            msg = f"the prompt must contain exactly one blank ({BLANK})"
            raise ValueError(msg)
        return prompt


class ExerciseSet(BaseModel):
    title: str
    items: list[ExerciseItem] = Field(min_length=5, max_length=10)


@dataclass(frozen=True, slots=True)
class FilledItem:
    record: ExerciseItemRecord
    answer: str


@dataclass(frozen=True, slots=True)
class Verdict:
    item_id: str
    correct: bool
    explanation: str


def append_set(
    text: str | None, *, key: str, exercises: ExerciseSet, set_number: int, today: date
) -> tuple[str, list[ExerciseItemRecord]]:
    """The file with one more set at its end (a new file gets front matter and a heading), and
    a record per item."""
    if text is None:
        meta: dict[str, object] = {
            "type": "exercises",
            "key": key,
            "title": exercises.title,  # a YAML value: any text is safe there
            "created": today.isoformat(),
        }
        text = join_front_matter(meta, f"\n# {_one_line(exercises.title)}\n")
    block = [f"\n## Set {set_number} · {today.isoformat()}\n\n"]
    for number, item in enumerate(exercises.items, start=1):
        # Model text stays on its line: a line break could add a heading or an item.
        answers = " / ".join(_one_line(answer) for answer in item.answers)
        block.append(f"{number}. {item.prompt}\n   > [!success]- Solution\n   > {answers}\n")
    path = str(exercises_path(key))
    records = [
        ExerciseItemRecord(
            id=f"{key}/{set_number}/{number}",
            path=path,
            set=set_number,
            number=number,
            prompt=item.prompt,
            answers=list(item.answers),
        )
        for number, item in enumerate(exercises.items, start=1)
    ]
    return text + "".join(block), records


def _one_line(text: str) -> str:
    return " ".join(text.split())


def _normal(text: str) -> str:
    return " ".join(text.casefold().split()).rstrip(".!? ")


def answer_matches(answer: str, accepted: Sequence[str]) -> bool:
    """Equal to an accepted answer, ignoring case, spacing and final punctuation."""
    given = _normal(answer)
    return any(given == _normal(candidate) for candidate in accepted)


def _item_line(lines: Sequence[str], set_number: int, number: int) -> int | None:
    """The index of item `number`'s line inside `## Set <set_number>`."""
    in_set = False
    for index, line in enumerate(lines):
        if line.startswith("## "):
            heading = line.rstrip("\r\n")
            in_set = heading == f"## Set {set_number}" or heading.startswith(
                f"## Set {set_number} "
            )
            continue
        if in_set and line.startswith(f"{number}. "):
            return index
    return None


def _answer(line: str, number: int, prompt: str) -> str | None:
    content = line.rstrip("\r\n")[len(f"{number}. ") :]
    if BLANK in content:
        return None
    before, after = (part.strip() for part in prompt.split(BLANK, 1))
    written = content.strip()
    if len(written) < len(before) + len(after):
        return None
    if not (written.startswith(before) and written.endswith(after)):
        return None
    answer = written[len(before) : len(written) - len(after)].strip()
    return answer or None


def _judged(lines: Sequence[str], index: int) -> bool:
    """Whether the item on line `index` is already followed by a verdict line (`✓`, `✗ …`),
    whoever wrote it: a verdict is never written twice."""
    following = lines[index + 1].strip() if index + 1 < len(lines) else ""
    return following.startswith((VERDICT_RIGHT, VERDICT_WRONG))


def filled_items(text: str, records: Sequence[ExerciseItemRecord]) -> list[FilledItem]:
    """Items without a verdict whose blank the learner replaced, with what they wrote. An item
    the learner rewrote beyond recognition, or already followed by a verdict line, is skipped."""
    lines = text.splitlines(keepends=True)
    filled: list[FilledItem] = []
    for record in records:
        if record.verdict is not None:
            continue
        index = _item_line(lines, record.set, record.number)
        if index is None or _judged(lines, index):
            continue
        answer = _answer(lines[index], record.number, record.prompt)
        if answer is not None:
            filled.append(FilledItem(record=record, answer=answer))
    return filled


def write_verdicts(text: str, verdicts: Sequence[tuple[FilledItem, Verdict]]) -> str:
    """One line under each item, before its callout: `✓`, or `✗ <answer>: <why>`."""
    lines = text.splitlines(keepends=True)
    inserts: list[tuple[int, str]] = []
    for item, verdict in verdicts:
        index = _item_line(lines, item.record.set, item.record.number)
        if index is None:
            continue
        expected = " ".join(item.record.answers[0].split())
        why = " ".join(verdict.explanation.split())
        mark = f"   {VERDICT_RIGHT}" if verdict.correct else f"   {VERDICT_WRONG} {expected}: {why}"
        inserts.append((index, mark))
    for index, mark in sorted(inserts, key=lambda insert: insert[0], reverse=True):
        if not lines[index].endswith("\n"):
            lines[index] += "\n"
        lines.insert(index + 1, mark + "\n")
    return "".join(lines)
