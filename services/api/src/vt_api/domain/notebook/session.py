"""The session note: the transcript and corrections the code writes when a conversation ends,
and the keys the Notes pass adds to its front matter afterwards. The body is written once and
never rewritten; the agent changes only `AGENT_KEYS`."""

from collections.abc import Sequence
from dataclasses import dataclass, field
from datetime import date, datetime, time
from pathlib import PurePosixPath
from typing import Final, Literal

from vt_api.domain.notebook.frontmatter import (
    FrontMatterError,
    join_front_matter,
    split_front_matter,
)
from vt_api.domain.notebook.paths import slugify
from vt_contracts.learner import CefrLevel
from vt_contracts.ws import CorrectionItem

type TurnSource = Literal["text", "voice"]

AGENT_KEYS: Final = (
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
"""The front matter keys the Notes pass owns; every other key and the body are the learner's."""


@dataclass(frozen=True, slots=True)
class NoteCorrection:
    corrected: str
    items: tuple[CorrectionItem, ...]


@dataclass(slots=True)
class Turn:
    turn_id: str
    source: TurnSource
    learner: str
    tutor: str = ""
    interrupted: bool = False
    correction: NoteCorrection | None = None


class SessionRecord:
    """What a conversation said, built turn by turn by the realtime session. Replies and
    corrections arrive in any order: each finds its turn by id, and one for an unknown turn is
    dropped."""

    def __init__(self, *, started: datetime, level: CefrLevel, conversation_model: str) -> None:
        self._started = started
        self.level: CefrLevel = level
        self.conversation_model = conversation_model
        self._turns: dict[str, Turn] = {}

    @property
    def started(self) -> datetime:
        return self._started

    @property
    def turns(self) -> tuple[Turn, ...]:
        return tuple(self._turns.values())

    def learner(self, turn_id: str, text: str, source: TurnSource) -> None:
        self._turns[turn_id] = Turn(turn_id=turn_id, source=source, learner=text)

    def tutor(self, turn_id: str, text: str, *, interrupted: bool) -> None:
        if turn := self._turns.get(turn_id):
            turn.tutor = text
            turn.interrupted = interrupted

    def correction(self, turn_id: str, corrected: str, items: Sequence[CorrectionItem]) -> None:
        """No items means nothing to fix: the turn keeps no correction."""
        if items and (turn := self._turns.get(turn_id)):
            turn.correction = NoteCorrection(corrected=corrected, items=tuple(items))


@dataclass(frozen=True, slots=True)
class NoteMistake:
    key: str
    label: str
    examples: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class SessionMeta:
    path: PurePosixPath
    started: datetime
    notes: Literal["pending", "done"]
    attempts: int
    title: str | None
    summary: str | None
    mistakes: tuple[NoteMistake, ...] = field(default=())
    requests: tuple[str, ...] = field(default=())
    ended: datetime | None = None
    """When the conversation ended; `None` when the note has no readable `ended`."""


def _turn_lines(turn: Turn) -> list[str]:
    you = "**You:**" if turn.source == "text" else "**You (voice):**"
    lines = [f"{you} {turn.learner}\n\n"]
    if turn.correction is not None and turn.correction.items:
        quote = [f"> **Correction:** {turn.correction.corrected}\n"]
        quote += [
            f"> - ~~{item.original}~~ → **{item.suggestion}**: {item.explanation}\n"
            for item in turn.correction.items
        ]
        lines.append("".join(quote) + "\n")
    if turn.tutor:
        interrupted = " *(interrupted)*" if turn.interrupted else ""
        lines.append(f"**Tutor:** {turn.tutor}{interrupted}\n\n")
    return lines


def render_session_note(record: SessionRecord, ended: datetime) -> str:
    meta: dict[str, object] = {
        "type": "session",
        "started": record.started.replace(microsecond=0).isoformat(),
        "ended": ended.replace(microsecond=0).isoformat(),
        "level": record.level,
        "conversation_model": record.conversation_model,
        "notes": "pending",
        "notes_attempts": 0,
        "notes_error": None,
    }
    body = "\n## Conversation\n\n" + "".join(
        line for turn in record.turns for line in _turn_lines(turn)
    )
    return join_front_matter(meta, body)


def _datetime(value: object) -> datetime | None:
    """A start time; one written without an offset (by hand, say) is the api's local time."""
    if isinstance(value, str):
        try:
            value = datetime.fromisoformat(value)
        except ValueError:
            return None
    try:
        if isinstance(value, datetime):
            return value if value.tzinfo is not None else value.astimezone()
        if isinstance(value, date):
            return datetime.combine(value, time()).astimezone()
    except ValueError, OverflowError:
        return None  # a placeholder such as 0001-01-01 has no local time
    return None


def _text(value: object) -> str | None:
    return value if isinstance(value, str) else None


def _strings(value: object) -> tuple[str, ...]:
    return tuple(item for item in value if isinstance(item, str)) if isinstance(value, list) else ()


def _mistakes(value: object) -> tuple[NoteMistake, ...]:
    if not isinstance(value, list):
        return ()
    mistakes: list[NoteMistake] = []
    for item in value:
        if not isinstance(item, dict):
            continue
        key, label = item.get("key"), item.get("label")
        if isinstance(key, str) and key.strip():
            label_text = label if isinstance(label, str) and label else key
            # A key edited by hand ("Past Simple") still counts with `past-simple`.
            slug = slugify(key, fallback="mistake")
            mistakes.append(NoteMistake(slug, label_text, _strings(item.get("examples"))))
    return tuple(mistakes)


def read_session_meta(path: PurePosixPath, text: str) -> SessionMeta | None:
    """The note's front matter, or `None` when it is not a readable session note."""
    try:
        meta, _ = split_front_matter(text)
    except FrontMatterError:
        return None
    started = _datetime(meta.get("started"))
    if meta.get("type") != "session" or started is None:
        return None
    attempts = meta.get("notes_attempts")
    return SessionMeta(
        path=path,
        started=started,
        notes="done" if meta.get("notes") == "done" else "pending",
        attempts=attempts if isinstance(attempts, int) and not isinstance(attempts, bool) else 0,
        title=_text(meta.get("title")),
        summary=_text(meta.get("summary")),
        mistakes=_mistakes(meta.get("mistakes")),
        requests=_strings(meta.get("requests")),
        ended=_datetime(meta.get("ended")),
    )


def transcript_for_model(text: str, budget: int) -> str:
    """The note's body, or its first and last `budget // 2` characters when it is longer."""
    try:
        _, body = split_front_matter(text)
    except FrontMatterError:
        body = text
    if len(body) <= budget:
        return body
    half = budget // 2
    return body[:half] + "\n\n[…]\n\n" + body[len(body) - half :]
