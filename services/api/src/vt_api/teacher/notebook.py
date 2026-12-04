"""The note-taker's side: what it is asked after a conversation (the Notes pass) and for study
material (a plan, then exercises or a guide), and the shapes its JSON answers must have. The
code validates every answer and does the filing; the model never chooses a path."""

from collections.abc import Sequence
from datetime import date
from typing import Annotated, Literal

import yaml
from pydantic import BaseModel, Field, StringConstraints, field_validator

from vt_api.domain.llm import ChatMessage
from vt_api.domain.notebook.exercises import FilledItem
from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import ProgressData, ProgressOps
from vt_api.teacher import prompts
from vt_api.teacher.conversation import explanation_language
from vt_contracts.learner import LearnerProfile

# ---------------------------------------------------------------- answers


class MistakeAnswer(BaseModel):
    key: str
    label: str
    examples: list[str] = Field([], max_length=5)


class VocabularyAnswer(BaseModel):
    term: str
    meaning: str
    example: str = ""


class VerdictAnswer(BaseModel):
    item: str
    correct: bool
    explanation: str = ""


class NotesAnswer(BaseModel):
    """What the Notes pass returns for one conversation."""

    title: Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=120)]
    summary: str = Field(max_length=600)
    topic: str
    mistakes: list[MistakeAnswer] = Field([], max_length=10)
    vocabulary: list[VocabularyAnswer] = Field([], max_length=15)
    progress: ProgressOps = ProgressOps()
    verdicts: list[VerdictAnswer] = []
    requests: list[str] = Field([], max_length=5)

    @field_validator("mistakes", "vocabulary", "verdicts", "requests", mode="before")
    @classmethod
    def _null_is_empty(cls, value: object) -> object:
        # Small models often write `null` for "nothing": not worth a retry.
        return [] if value is None else value


class CheckAnswer(BaseModel):
    """What a check of the learner's answers returns: the same verdicts as the Notes pass."""

    verdicts: list[VerdictAnswer] = []

    @field_validator("verdicts", mode="before")
    @classmethod
    def _null_is_empty(cls, value: object) -> object:
        return [] if value is None else value


class MaterialPlan(BaseModel):
    """What a material request becomes: exercises on a key, or a guide in a category. The file
    name comes from the title."""

    kind: Literal["exercises", "guide"]
    title: str = Field(min_length=1, max_length=120)
    key: str | None = None
    category: str | None = None
    outline: list[str] = Field([], max_length=12)


# ---------------------------------------------------------------- messages


KNOWN_KEYS_SHOWN = 40
"""The most frequent keys only: the list grows for months and a small model's context does not."""


def _keys(known_keys: Sequence[KeyCount]) -> str:
    shown = known_keys[:KNOWN_KEYS_SHOWN]
    return "\n".join(f"{count.key}: {count.label}" for count in shown) or "(none yet)"


def _progress(progress: ProgressData | None) -> str:
    if progress is None:
        return "(none yet)"
    data = progress.model_dump(mode="json", exclude={"type", "updated"}, exclude_none=True)
    return yaml.safe_dump(data, sort_keys=False, allow_unicode=True, width=1000).strip()


def _items(to_check: Sequence[FilledItem]) -> str:
    lines = [
        f"{item.record.id} | {item.record.prompt} | {' / '.join(item.record.answers)} | "
        f"{item.answer}"
        for item in to_check
    ]
    return "\n".join(lines) or "(none)"


def _request(request: str | None) -> str:
    return f"\n\nThe learner asked for: {request}" if request else ""


def notes_messages(
    *,
    transcript: str,
    profile: LearnerProfile,
    native_language: str,
    known_keys: Sequence[KeyCount],
    progress: ProgressData | None,
    to_check: Sequence[FilledItem],
    today: date,
) -> list[ChatMessage]:
    system = prompts.NOTES.substitute(
        level=profile.level,
        language=explanation_language(profile, native_language),
        json_only=prompts.JSON_ONLY,
    )
    user = prompts.NOTES_CONTEXT.substitute(
        today=today.isoformat(),
        keys=_keys(known_keys),
        progress=_progress(progress),
        items=_items(to_check),
        transcript=transcript,
    )
    return [ChatMessage("system", system), ChatMessage("user", user)]


def check_messages(
    *, profile: LearnerProfile, native_language: str, to_check: Sequence[FilledItem]
) -> list[ChatMessage]:
    """Judge the answers the learner asked to have checked, outside any conversation."""
    system = prompts.CHECK.substitute(
        level=profile.level,
        language=explanation_language(profile, native_language),
        json_only=prompts.JSON_ONLY,
    )
    user = prompts.CHECK_CONTEXT.substitute(items=_items(to_check))
    return [ChatMessage("system", system), ChatMessage("user", user)]


def plan_messages(
    *,
    request: str,
    profile: LearnerProfile,
    native_language: str,
    known_keys: Sequence[KeyCount],
    avoid: Sequence[str],
) -> list[ChatMessage]:
    system = prompts.MATERIAL_PLAN.substitute(
        level=profile.level,
        language=explanation_language(profile, native_language),
        json_only=prompts.JSON_ONLY,
    )
    user = prompts.MATERIAL_CONTEXT.substitute(
        keys=_keys(known_keys), avoid="\n".join(avoid) or "(nothing)", request=request
    )
    return [ChatMessage("system", system), ChatMessage("user", user)]


def exercises_messages(
    *,
    key: str,
    label: str,
    examples: Sequence[str],
    profile: LearnerProfile,
    native_language: str,
    request: str | None,
) -> list[ChatMessage]:
    system = prompts.EXERCISES.substitute(
        level=profile.level,
        language=explanation_language(profile, native_language),
        json_only=prompts.JSON_ONLY,
    )
    user = prompts.EXERCISES_CONTEXT.substitute(
        label=label or key,
        examples="\n".join(f"- {example}" for example in examples) or "(none)",
        request=_request(request),
    )
    return [ChatMessage("system", system), ChatMessage("user", user)]


def guide_messages(
    *, plan: MaterialPlan, profile: LearnerProfile, native_language: str, request: str | None
) -> list[ChatMessage]:
    system = prompts.GUIDE.substitute(
        level=profile.level,
        language=explanation_language(profile, native_language),
        title=plan.title,
    )
    user = prompts.GUIDE_CONTEXT.substitute(
        title=plan.title,
        outline="\n".join(f"- {heading}" for heading in plan.outline) or "(your choice)",
        request=_request(request),
    )
    return [ChatMessage("system", system), ChatMessage("user", user)]


def retry_messages(messages: Sequence[ChatMessage], raw: str, problem: str) -> list[ChatMessage]:
    """The first attempt, the unusable answer, and what was wrong with it."""
    retry = prompts.RETRY.substitute(problem=problem.rstrip(". "))
    return [*messages, ChatMessage("assistant", raw), ChatMessage("user", retry)]
