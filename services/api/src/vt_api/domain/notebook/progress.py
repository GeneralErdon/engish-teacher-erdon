"""`progress.md`: the learner's goals, focus and advice in its front matter. The agent changes it
only through validated operations, applied to the file as it is on disk, and never undoes what
the learner did: it adds and closes goals, never reopens, retitles or deletes one, and a focus
or advice the learner wrote is theirs until they empty it."""

from dataclasses import dataclass
from datetime import date, datetime
from typing import Final, Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator, model_validator

from vt_api.domain.notebook.frontmatter import (
    FrontMatterError,
    join_front_matter,
    set_keys,
    split_front_matter,
)

PROGRESS_BODY: Final = (
    "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n"
)
GOAL_TITLE_MAX: Final = 200


class Goal(BaseModel):
    """A goal; one written by hand as a plain string is an active goal with that title."""

    model_config = ConfigDict(extra="allow")

    id: str | None = None
    title: str = Field(min_length=1, max_length=GOAL_TITLE_MAX)
    status: Literal["active", "done", "dropped"] = "active"
    since: date | None = None

    @model_validator(mode="before")
    @classmethod
    def _plain_string(cls, value: object) -> object:
        return {"title": value} if isinstance(value, str) else value


class ProgressData(BaseModel):
    model_config = ConfigDict(extra="allow")

    type: Literal["progress"] = "progress"
    goals: list[Goal] = []
    focus: str | None = None
    advice: list[str] = []
    updated: datetime | None = None

    @field_validator("goals", "advice", mode="before")
    @classmethod
    def _empty_list(cls, value: object) -> object:
        # `goals:` with nothing after it, as Obsidian writes an empty property, is YAML null.
        return [] if value is None else value


class BrokenProgressError(ValueError):
    """`progress.md` cannot be read: its YAML does not parse, or a field has the wrong type."""

    def __init__(self, message: str, line: int | None = None) -> None:
        super().__init__(message if line is None else f"Line {line}: {message}")
        self.message = message
        self.line = line


class GoalClose(BaseModel):
    id: str
    status: Literal["done", "dropped"]


class ProgressOps(BaseModel):
    """What the Notes pass may do to `progress.md`."""

    add_goals: list[str] = Field([], max_length=2)
    close_goals: list[GoalClose] = []
    focus: str | None = None
    advice: list[str] | None = Field(None, max_length=5)


@dataclass(frozen=True, slots=True)
class AgentWrote:
    """The focus and advice the agent last wrote: a different value in the file is the
    learner's."""

    focus: str | None
    advice: tuple[str, ...] | None


def read_progress(text: str | None) -> ProgressData:
    if text is None:
        return ProgressData()
    try:
        meta, body = split_front_matter(text)
    except FrontMatterError as error:
        raise BrokenProgressError(error.message, error.line) from None
    if body == text and text.splitlines()[:1] == ["---"]:
        # It opens front matter that never closes: writing a fresh block on top would bring
        # back goals the learner closed, so the file waits for the learner to fix it.
        msg = "The front matter has no closing `---` line."
        raise BrokenProgressError(msg, 1)
    try:
        return ProgressData.model_validate(meta)
    except ValidationError as error:
        first = error.errors(include_input=False, include_url=False)[0]
        where = ".".join(str(part) for part in first["loc"])
        raise BrokenProgressError(f"{where}: {first['msg']}") from None


def _goal_yaml(goal: Goal) -> dict[str, object]:
    return goal.model_dump()


def _keys(text: str | None) -> set[str]:
    return set(split_front_matter(text)[0]) if text is not None else set()


def apply_progress(
    text: str | None, ops: ProgressOps, *, wrote: AgentWrote, today: date, now: datetime
) -> tuple[str, AgentWrote]:
    """`text` with the operations applied, and what the agent now owns. Raises
    `BrokenProgressError` when the file cannot be read: the agent then leaves it alone."""
    data = read_progress(text)
    taken = {goal.id for goal in data.goals if goal.id}
    read_ids = frozenset(taken)

    def next_id() -> str:
        number = 1
        while f"g{number}" in taken:
            number += 1
        taken.add(f"g{number}")
        return f"g{number}"

    goals = [
        goal.model_copy(update={"id": goal.id or next_id(), "since": goal.since or today})
        for goal in data.goals
    ]
    titles = {goal.title.casefold() for goal in goals}
    for raw in ops.add_goals:
        title = raw.strip()[:GOAL_TITLE_MAX].strip()
        if title and title.casefold() not in titles:
            titles.add(title.casefold())
            goals.append(Goal(id=next_id(), title=title, status="active", since=today))
    # Only goals that had their id in the file as read: an id given out in this pass (to a goal
    # the learner typed while the model was answering, or one just added) is not the goal the
    # model meant.
    closing = {close.id: close.status for close in ops.close_goals if close.id in read_ids}
    goals = [
        goal.model_copy(update={"status": closing[goal.id]})
        if goal.status == "active" and goal.id in closing
        else goal
        for goal in goals
    ]

    focus, wrote_focus = data.focus, wrote.focus
    if not data.focus or data.focus == wrote.focus:  # the agent's to change
        if ops.focus is not None:
            focus = ops.focus
        wrote_focus = focus
    advice, wrote_advice = data.advice, wrote.advice
    if not data.advice or tuple(data.advice) == wrote.advice:
        if ops.advice is not None:
            advice = list(ops.advice)
        wrote_advice = tuple(advice)

    updates: dict[str, object] = {}
    if "type" not in _keys(text):
        updates["type"] = "progress"
    goals_yaml = [_goal_yaml(goal) for goal in goals]
    if goals_yaml != [_goal_yaml(goal) for goal in data.goals]:
        updates["goals"] = goals_yaml  # untouched goals keep the learner's lines and comments
    if focus != data.focus:
        updates["focus"] = focus
    if advice != data.advice:
        updates["advice"] = advice
    updates["updated"] = now.replace(microsecond=0).isoformat()
    if text is None:
        new_file: dict[str, object] = {
            "type": "progress",
            "goals": goals_yaml,
            "focus": focus,
            "advice": advice,
            "updated": updates["updated"],
        }
        written = join_front_matter(new_file, PROGRESS_BODY)
    else:
        written = set_keys(text, updates)
    return written, AgentWrote(focus=wrote_focus, advice=wrote_advice)
