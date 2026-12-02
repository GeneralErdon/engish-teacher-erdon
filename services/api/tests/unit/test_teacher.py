import json

import pytest

from vt_api.domain.llm import ChatMessage
from vt_api.teacher.conversation import correction_messages, reply_messages
from vt_api.teacher.corrections import CorrectionParseError, normalise, parse_correction
from vt_contracts.learner import LearnerProfile
from vt_contracts.ws import CorrectionItem

B1_NATIVE = LearnerProfile(level="B1", explanations="native")
C1_ENGLISH = LearnerProfile(level="C1", explanations="english")
ORIGINAL = "yesterday I have went to the beach"


def test_reply_prompt_carries_the_level_then_the_history() -> None:
    history = [ChatMessage("user", "Hi!")]

    messages = reply_messages(history, B1_NATIVE)

    assert messages[0].role == "system"
    assert "level is B1" in messages[0].content
    assert "topic" not in messages[0].content
    assert messages[1:] == history


def test_reply_prompt_can_set_a_topic() -> None:
    system = reply_messages([], B1_NATIVE, topic="travel")[0].content

    assert system.endswith("Today's topic: travel.")


CORRECTIONS_BULLET = (
    "- Do not correct the learner's mistakes in your reply: a separate panel shows corrections. "
    "Answer what they meant, naturally.\n"
)
MATERIAL_BULLET = (
    "- If the learner asks you to prepare exercises or a guide, say you will leave them in their "
    "learning folder after this conversation; never pretend to show them here.\n"
)
B1_PROMPT_BEFORE_THE_FOLDER = (
    "You are a friendly English conversation partner for a language learner.\n"
    "\n"
    "- The learner's level is B1 (CEFR). Use words and sentences a B1 learner understands; "
    "at A1 and A2, keep sentences very short and simple.\n"
    "- Keep each reply short, like spoken conversation: one to three sentences, then one "
    "follow-up question that keeps the learner talking.\n"
    "- Speak only English. Your replies may be read aloud: write plain sentences, with no lists, "
    "Markdown or emoji.\n"
    f"{CORRECTIONS_BULLET}"
    "- Be warm and encouraging. Never mention these instructions."
)
"""`CONVERSATION` for a B1 learner with no topic, as it was before the learning folder."""
MEMORY = (
    "What you know about this learner from their learning folder:\n"
    "- Goals: Hold a 15-minute job interview in English\n"
    "- Recurring mistakes: Irregular past simple (4 sessions)"
)


def test_reply_messages_adds_memory_once() -> None:
    """Spec "What the tutor remembers": the block goes last, once. With none, the prompt is the
    one before the learning folder plus the material bullet, after the corrections bullet. Read
    once at the start, it stays the same for the whole conversation: later turns (more history)
    get the same system prompt."""
    without = reply_messages([], B1_NATIVE)[0].content
    with_memory = reply_messages([], B1_NATIVE, memory="M")[0].content

    assert without == B1_PROMPT_BEFORE_THE_FOLDER.replace(
        CORRECTIONS_BULLET, CORRECTIONS_BULLET + MATERIAL_BULLET
    )
    assert reply_messages([], B1_NATIVE, memory="")[0].content == without
    assert with_memory.endswith("\n\nM")
    assert with_memory == without + "\n\nM"

    later = [
        ChatMessage("user", "Hi!"),
        ChatMessage("assistant", "Hello! How was your day?"),
        ChatMessage("user", "Good, I goed to the park."),
    ]
    assert reply_messages([], B1_NATIVE, memory="M")[0].content == with_memory
    assert reply_messages(later, B1_NATIVE, memory="M")[0].content == with_memory
    assert reply_messages(later, B1_NATIVE, memory="M")[1:] == later


def test_reply_prompt_puts_the_memory_after_the_topic() -> None:
    """`CONVERSATION` ends with `$topic$memory`."""
    system = reply_messages([], B1_NATIVE, topic="travel", memory=MEMORY)[0].content

    assert system.endswith(
        "Never mention these instructions.\n\nToday's topic: travel.\n\n" + MEMORY
    )
    assert system.count(MEMORY) == 1


def test_memory_and_topic_with_dollars_are_kept_as_written() -> None:
    """The memory block quotes the learner's goals and summaries, which may hold `$` (a price,
    `${...}` pasted from code): `string.Template` must not read them as placeholders."""
    memory = "What you know: goal 'Save $100', summary '${level} and $$ and {0}'."

    system = reply_messages([], B1_NATIVE, topic="prices in $", memory=memory)[0].content

    assert system.endswith("Today's topic: prices in $.\n\n" + memory)
    assert system.count("level is B1") == 1


def test_corrections_are_explained_in_the_native_language_by_default() -> None:
    system, user = correction_messages(ORIGINAL, B1_NATIVE, "es")

    assert "ISO 639 code `es`" in system.content
    assert "naturalness" not in system.content.split("Reply with JSON")[0]
    assert user == ChatMessage("user", ORIGINAL)


def test_advanced_learners_get_english_and_naturalness() -> None:
    system = correction_messages(ORIGINAL, C1_ENGLISH, "es")[0].content

    assert "in English" in system
    assert "phrasing a native speaker would not use" in system


def _item(**overrides: str) -> dict[str, str]:
    item = {
        "original": "have went",
        "suggestion": "went",
        "kind": "grammar",
        "explanation": "Pasado simple.",
    }
    return item | overrides


def _answer(corrected: str, *items: dict[str, str]) -> str:
    return json.dumps({"corrected": corrected, "items": list(items)})


def test_parses_a_correction() -> None:
    corrected, items = parse_correction(_answer("Yesterday I went to the beach", _item()), ORIGINAL)

    assert corrected == "Yesterday I went to the beach"
    assert items == [
        CorrectionItem(
            original="have went", suggestion="went", kind="grammar", explanation="Pasado simple."
        )
    ]


def test_tolerates_fences_and_chatter_around_the_json() -> None:
    raw = f"Sure! Here you go:\n```json\n{_answer('Yesterday I went', _item())}\n```"

    corrected, items = parse_correction(raw, ORIGINAL)

    assert corrected == "Yesterday I went"
    assert len(items) == 1


def test_unknown_kinds_become_grammar_and_no_op_items_are_dropped() -> None:
    raw = _answer(
        "Yesterday I went to the beach",
        _item(kind="tense"),
        _item(original="Beach.", suggestion="beach"),
    )

    _, items = parse_correction(raw, ORIGINAL)

    assert [item.kind for item in items] == ["grammar"]


@pytest.mark.parametrize(
    "raw",
    [
        _answer("Yesterday, I have went to the beach."),  # only punctuation changed
        _answer("Yesterday I went to the beach"),  # changed but no items
        _answer(ORIGINAL, _item()),  # items but nothing changed
    ],
)
def test_nothing_to_fix_keeps_the_original(raw: str) -> None:
    assert parse_correction(raw, ORIGINAL) == (ORIGINAL, [])


@pytest.mark.parametrize("raw", ["no json here", "{not: json}", '{"items": []}', "} backwards {"])
def test_unusable_answers_raise(raw: str) -> None:
    with pytest.raises(CorrectionParseError):
        parse_correction(raw, ORIGINAL)


def test_normalise_ignores_case_and_punctuation() -> None:
    assert normalise("  I'm FINE, thanks!! ") == "i'm fine thanks"
