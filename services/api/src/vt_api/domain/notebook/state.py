"""The agent's bookkeeping, `.tutor/state.json`: what it created (so a deleted file is not made
again), the exercise items it is waiting to check, the material requests not done yet, and the
focus and advice it last wrote (so the learner's own edits can be told apart)."""

import json
from collections.abc import Collection
from datetime import date
from typing import Final, Literal

from pydantic import BaseModel, ConfigDict, ValidationError

STATE_VERSION: Final = 1

type MaterialKind = Literal["exercises", "guide"]


class _Model(BaseModel):
    model_config = ConfigDict(extra="forbid")


class CreatedFile(_Model):
    path: str
    kind: MaterialKind
    key: str
    created: date


class ExerciseItemRecord(_Model):
    id: str
    """`<key>/<set>/<number>`."""
    path: str
    set: int
    number: int
    prompt: str
    answers: list[str]
    verdict: Literal["right", "wrong"] | None = None


class QueuedRequest(_Model):
    id: str
    text: str
    source: Literal["conversation", "api"]
    attempts: int = 0
    error: str | None = None


class FailedRequest(_Model):
    id: str
    text: str
    error: str


class NotebookState(_Model):
    version: Literal[1] = 1
    created: list[CreatedFile] = []
    deleted: list[CreatedFile] = []
    items: list[ExerciseItemRecord] = []
    requests: list[QueuedRequest] = []
    failed: list[FailedRequest] = []
    agent_focus: str | None = None
    agent_advice: list[str] | None = None


class StateError(ValueError):
    """`state.json` is not valid JSON or does not match the schema."""


def parse_state(text: str) -> NotebookState:
    try:
        data = json.loads(text)
    except json.JSONDecodeError as error:
        msg = f"state.json is not valid JSON: {error.msg}"
        raise StateError(msg) from None
    if not isinstance(data, dict):
        msg = "state.json must hold an object."
        raise StateError(msg)
    try:
        return NotebookState.model_validate(data)
    except ValidationError as error:
        msg = f"state.json does not match its schema ({error.error_count()} problems)."
        raise StateError(msg) from None


def dump_state(state: NotebookState) -> str:
    return json.dumps(state.model_dump(mode="json"), indent=2, ensure_ascii=False) + "\n"


def reconcile(state: NotebookState, existing: Collection[str]) -> NotebookState:
    """Files the agent created that are gone were deleted by the learner: remember them, and
    forget the exercise items they held."""
    gone = [created for created in state.created if created.path not in existing]
    if not gone and all(item.path in existing for item in state.items):
        return state
    return state.model_copy(
        update={
            "created": [created for created in state.created if created.path in existing],
            "deleted": [*state.deleted, *gone],
            "items": [item for item in state.items if item.path in existing],
        }
    )


def was_deleted(state: NotebookState, kind: MaterialKind, key: str) -> bool:
    return any(deleted.kind == kind and deleted.key == key for deleted in state.deleted)
