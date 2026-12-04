"""The tutor's side of the conversation: prompts for replies and for corrections."""

from collections.abc import Sequence

from vt_api.domain.llm import ChatMessage
from vt_api.teacher import prompts
from vt_contracts.learner import LearnerProfile

ADVANCED_LEVELS = frozenset({"B2", "C1", "C2"})


def explanation_language(profile: LearnerProfile, native_language: str) -> str:
    """The language explanations (and the learning folder's notes) are written in."""
    if profile.explanations == "english":
        return "English"
    return f"the learner's native language (ISO 639 code `{native_language}`)"


def reply_messages(
    history: Sequence[ChatMessage],
    profile: LearnerProfile,
    topic: str | None = None,
    memory: str = "",
) -> list[ChatMessage]:
    """The system prompt for `profile` (with what the learning folder remembers, read once when
    the conversation starts, so the prompt never changes during it), then the conversation."""
    system = prompts.CONVERSATION.substitute(
        level=profile.level,
        topic=prompts.TOPIC.substitute(topic=topic) if topic else "",
        memory=f"\n\n{memory}" if memory else "",
    )
    return [ChatMessage("system", system), *history]


def correction_messages(
    text: str, profile: LearnerProfile, native_language: str
) -> list[ChatMessage]:
    """Ask for corrections of one learner message, explained in the chosen language."""
    language = explanation_language(profile, native_language)
    system = prompts.CORRECTIONS.substitute(
        level=profile.level,
        language=language,
        naturalness=prompts.NATURALNESS if profile.level in ADVANCED_LEVELS else "",
    )
    return [ChatMessage("system", system), ChatMessage("user", text)]
