"""What the tutor knows about the learner at the start of a conversation: a short block, read
from the learning folder once, that goes into the system prompt and stays the same throughout."""

from collections.abc import Sequence
from typing import Final

from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import ProgressData

MEMORY_MAX_CHARS: Final = 1500
_HEADER: Final = "What you know about this learner from their learning folder:"
_LAST: Final = "- Last session: "
_MOST: Final = 5


def _sessions(count: int) -> str:
    return f"{count} session" if count == 1 else f"{count} sessions"


def memory_block(
    progress: ProgressData | None, counts: Sequence[KeyCount], last_summary: str | None
) -> str:
    """`""` when there is nothing to say; at most `MEMORY_MAX_CHARS`, the last session's summary
    shortened first."""
    lines: list[str] = []
    if progress is not None:
        active = [goal.title for goal in progress.goals if goal.status == "active"][:_MOST]
        if active:
            lines.append("- Goals: " + "; ".join(active))
        if progress.focus and progress.focus.strip():
            lines.append(f"- Focus: {progress.focus.strip()}")
    if counts:
        mistakes = (f"{count.label} ({_sessions(count.sessions)})" for count in counts[:_MOST])
        lines.append("- Recurring mistakes: " + "; ".join(mistakes))
    summary = (last_summary or "").strip()
    if not lines and not summary:
        return ""
    block = "\n".join([_HEADER, *lines])
    if summary:
        room = MEMORY_MAX_CHARS - len(block) - 1 - len(_LAST)
        if len(summary) > room:
            summary = summary[: max(room - 1, 0)].rstrip() + "…" if room > 1 else ""
        if summary:
            block += f"\n{_LAST}{summary}"
    return block[:MEMORY_MAX_CHARS]
