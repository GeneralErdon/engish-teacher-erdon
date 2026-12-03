"""The note-taker's prompts and answer formats (spec: "Mistake keys and recurrence", "Exercises",
"Guides", "The pipeline": "Invalid model output").

The Notes pass gets the keys already in use (`key: label`), `progress.md` as YAML and each
filled-in exercise item as `id | prompt | accepted answers | learner's answer`. Every JSON
prompt ends like `CORRECTIONS`: "Reply with JSON only, no other text, in exactly this shape:"
and the shape; the guide-writing prompt asks for Markdown instead. Answers are validated
strictly, ignoring extra fields; an invalid one gets one retry that says what was wrong.
"""

import json
import re
from collections.abc import Callable
from datetime import date

import pytest
from pydantic import BaseModel, ValidationError

from vt_api.domain.llm import ChatMessage
from vt_api.domain.notebook.answers import AnswerParseError, parse_json_answer
from vt_api.domain.notebook.exercises import ExerciseSet, FilledItem
from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import Goal, GoalClose, ProgressData, ProgressOps
from vt_api.domain.notebook.state import ExerciseItemRecord
from vt_api.teacher.conversation import correction_messages, explanation_language
from vt_api.teacher.notebook import (
    MaterialPlan,
    MistakeAnswer,
    NotesAnswer,
    VerdictAnswer,
    VocabularyAnswer,
    exercises_messages,
    guide_messages,
    notes_messages,
    plan_messages,
    retry_messages,
)
from vt_contracts.learner import LearnerProfile

B1_NATIVE = LearnerProfile(level="B1", explanations="native")
C1_ENGLISH = LearnerProfile(level="C1", explanations="english")
TODAY = date(2026, 12, 1)
JSON_ONLY = "Reply with JSON only, no other text, in exactly this shape:"

TRANSCRIPT = (
    "**You:** Yesterday I goed to a job interview.\n\n"
    "**Tutor:** That sounds exciting! How did it go?"
)
KNOWN_KEYS = [
    KeyCount(
        key="past-simple-irregular",
        label="Irregular past simple",
        sessions=4,
        examples=("I goed → I went",),
    ),
    KeyCount(key="articles", label="Articles", sessions=1, examples=()),
]
PROGRESS = ProgressData(
    goals=[Goal(id="g1", title="Hold a job interview in English", since=date(2026, 11, 20))],
    focus="Irregular past forms",
    advice=["Say the past form aloud before the sentence."],
)
RECORD = ExerciseItemRecord(
    id="past-simple-irregular/1/2",
    path="exercises/past-simple-irregular.md",
    set=1,
    number=2,
    prompt="Last summer we ____ (go) to the beach.",
    answers=["went"],
)
FILLED = FilledItem(record=RECORD, answer="gone")
GUIDE_PLAN = MaterialPlan(
    kind="guide",
    title="Phrases for job interviews",
    category="interviews",
    outline=["Introducing yourself", "Talking about past jobs", "Asking questions at the end"],
)


def _text(messages: list[ChatMessage]) -> str:
    """Everything the model reads, system and user alike."""
    return "\n".join(message.content for message in messages)


def _notes(
    *,
    profile: LearnerProfile = B1_NATIVE,
    known_keys: list[KeyCount] = KNOWN_KEYS,
    progress: ProgressData | None = PROGRESS,
    to_check: list[FilledItem] | None = None,
) -> list[ChatMessage]:
    return notes_messages(
        transcript=TRANSCRIPT,
        profile=profile,
        native_language="es",
        known_keys=known_keys,
        progress=progress,
        to_check=[FILLED] if to_check is None else to_check,
        today=TODAY,
    )


def _plan() -> list[ChatMessage]:
    return plan_messages(
        request="Exercises on irregular verbs, please",
        profile=B1_NATIVE,
        native_language="es",
        known_keys=KNOWN_KEYS,
        avoid=["exercises/articles.md", "guides/grammar/phrasal-verbs.md"],
    )


def _exercises(request: str | None = "With work situations") -> list[ChatMessage]:
    return exercises_messages(
        key="past-simple-irregular",
        label="Irregular past simple",
        examples=["I goed → I went", "she buyed → she bought"],
        profile=B1_NATIVE,
        native_language="es",
        request=request,
    )


def _guide(request: str | None = "A guide for my interview next week") -> list[ChatMessage]:
    return guide_messages(plan=GUIDE_PLAN, profile=B1_NATIVE, native_language="es", request=request)


# ---------------------------------------------------------------- the explanation language


@pytest.mark.parametrize(
    ("profile", "expected"),
    [
        pytest.param(B1_NATIVE, "the learner's native language (ISO 639 code `es`)", id="native"),
        pytest.param(C1_ENGLISH, "English", id="english"),
    ],
)
def test_explanation_language_is_the_corrections_text(
    profile: LearnerProfile, expected: str
) -> None:
    """The corrections prompt's wording, shared with the note-taker's prompts."""
    system = correction_messages("hi", profile, "es")[0].content

    assert explanation_language(profile, "es") == expected
    assert f"Write each explanation in {expected}," in system


# ---------------------------------------------------------------- the Notes prompt


def test_notes_messages_lists_keys_and_items() -> None:
    text = _text(_notes())

    assert "past-simple-irregular: Irregular past simple" in text
    assert "articles: Articles" in text
    assert "past-simple-irregular/1/2" in text
    assert "gone" in text
    assert explanation_language(B1_NATIVE, "es") in text


def test_notes_messages_show_each_item_as_one_line() -> None:
    """`id | prompt | accepted answers | learner's answer`, so a verdict can name its item."""
    text = _text(_notes())

    assert (
        "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | gone" in text
    )


def test_notes_messages_carry_the_transcript() -> None:
    assert TRANSCRIPT in _text(_notes())


def test_notes_messages_show_progress_as_yaml() -> None:
    text = _text(_notes())

    assert "id: g1" in text
    assert "title: Hold a job interview in English" in text
    assert "focus: Irregular past forms" in text


def test_notes_messages_name_the_ways_to_close_a_goal() -> None:
    """`close_goals` takes `done` or `dropped`: the model can only use what it is told."""
    text = _text(_notes())

    assert "done" in text
    assert "dropped" in text


def test_notes_messages_without_keys_progress_or_items() -> None:
    """A first conversation: no keys in use, no `progress.md` (or a broken one), nothing to
    check. The prompt still asks for the answer."""
    messages = _notes(known_keys=[], progress=None, to_check=[])

    assert JSON_ONLY in _text(messages)
    assert TRANSCRIPT in _text(messages)


# ---------------------------------------------------------------- JSON prompts and their shapes

NOTES_FIELDS = (
    *("title", "summary", "topic", "mistakes", "vocabulary", "progress", "verdicts", "requests"),
    *("key", "label", "examples"),  # a mistake
    *("term", "meaning", "example"),  # a word
    *("add_goals", "close_goals", "id", "status", "focus", "advice"),  # progress operations
    *("item", "correct", "explanation"),  # a verdict
)
PLAN_FIELDS = ("kind", "title", "key", "category", "outline")
EXERCISES_FIELDS = ("title", "items", "prompt", "answers")


@pytest.mark.parametrize(
    ("build", "fields"),
    [
        pytest.param(_notes, NOTES_FIELDS, id="notes"),
        pytest.param(_plan, PLAN_FIELDS, id="plan"),
        pytest.param(_exercises, EXERCISES_FIELDS, id="exercises"),
    ],
)
def test_json_prompts_end_with_the_shape(
    build: Callable[[], list[ChatMessage]], fields: tuple[str, ...]
) -> None:
    """The shape names every field the answer schema reads, so a model that follows it is
    valid: a prompt that says `"goals"` where the schema reads `add_goals` loses every goal."""
    (prompt,) = [message.content for message in build() if JSON_ONLY in message.content]
    shape = prompt.split(JSON_ONLY, 1)[1]

    assert "{" in shape
    missing = [field for field in fields if f'"{field}"' not in shape]
    assert missing == []


def test_guide_prompt_asks_for_markdown_only() -> None:
    """The writing call: the planned guide, in the explanation language, as Markdown."""
    text = _text(_guide())

    assert "Markdown" in text
    assert JSON_ONLY not in text
    assert GUIDE_PLAN.title in text
    assert all(heading in text for heading in GUIDE_PLAN.outline)
    assert explanation_language(B1_NATIVE, "es") in text
    assert "B1" in text
    assert "A guide for my interview next week" in text


def test_plan_messages_carry_the_request_keys_and_what_to_avoid() -> None:
    """Spec "`.tutor/state.json`": what the learner deleted goes into the Material prompts, and
    a request for an existing key appends to that key's file."""
    text = _text(_plan())

    assert "Exercises on irregular verbs, please" in text
    assert "past-simple-irregular" in text
    assert "exercises/articles.md" in text
    assert "guides/grammar/phrasal-verbs.md" in text


def test_exercises_messages_carry_the_mistake_and_the_request() -> None:
    text = _text(_exercises())

    assert "Irregular past simple" in text
    assert "I goed → I went" in text
    assert "she buyed → she bought" in text
    assert "With work situations" in text
    assert "B1" in text
    assert "____" in text  # the blank each item must contain


@pytest.mark.parametrize(
    "build",
    [pytest.param(_exercises, id="exercises"), pytest.param(_guide, id="guide")],
)
def test_no_request_is_not_written_as_none(
    build: Callable[[str | None], list[ChatMessage]],
) -> None:
    """Automatic material has no request: the prompt must not say "None"."""
    assert "None" not in _text(build(None))


# ---------------------------------------------------------------- answer schemas

MINIMAL_NOTES: dict[str, object] = {"title": "T", "summary": "S", "topic": "x"}
MISTAKE: dict[str, object] = {"key": "past-simple-irregular", "label": "Pasado simple irregular"}
WORD: dict[str, object] = {"term": "résumé", "meaning": "currículum"}


def test_notes_answer_defaults() -> None:
    answer = NotesAnswer.model_validate(MINIMAL_NOTES)

    assert (answer.title, answer.summary, answer.topic) == ("T", "S", "x")
    assert answer.mistakes == []
    assert answer.vocabulary == []
    assert answer.verdicts == []
    assert answer.requests == []
    assert answer.progress == ProgressOps()


def test_nested_answer_defaults() -> None:
    assert MistakeAnswer.model_validate(MISTAKE).examples == []
    assert VocabularyAnswer.model_validate(WORD).example == ""
    verdict = VerdictAnswer.model_validate({"item": "past-simple-irregular/1/2", "correct": True})
    assert verdict.explanation == ""


@pytest.mark.parametrize(
    ("field", "value"),
    [
        pytest.param("title", "", id="empty-title"),
        pytest.param("title", "t" * 121, id="title-over-120"),
        pytest.param("summary", "s" * 601, id="summary-over-600"),
        pytest.param("mistakes", [MISTAKE] * 11, id="mistakes-over-10"),
        pytest.param("vocabulary", [WORD] * 16, id="vocabulary-over-15"),
        pytest.param("requests", ["More exercises"] * 6, id="requests-over-5"),
        pytest.param("mistakes", [MISTAKE | {"examples": ["e"] * 6}], id="mistake-examples-over-5"),
    ],
)
def test_notes_answer_limits(field: str, value: object) -> None:
    with pytest.raises(ValidationError):
        NotesAnswer.model_validate(MINIMAL_NOTES | {field: value})


def test_notes_answer_at_its_limits_is_valid() -> None:
    answer = NotesAnswer.model_validate(
        {
            "title": "t" * 120,
            "summary": "s" * 600,
            "topic": "x",
            "mistakes": [MISTAKE | {"examples": ["e"] * 5}] * 10,
            "vocabulary": [WORD] * 15,
            "requests": ["More exercises"] * 5,
        }
    )

    assert len(answer.mistakes) == 10
    assert len(answer.vocabulary) == 15
    assert len(answer.requests) == 5


def test_a_full_notes_answer_parses() -> None:
    """What a model answers, fenced as models often do, parses into the schema."""
    full = {
        "title": "Entrevista de trabajo",
        "summary": "Hablaste de una entrevista de trabajo.",
        "topic": "job interviews",
        "mistakes": [
            {
                "key": "past-simple-irregular",
                "label": "Pasado simple irregular",
                "examples": ["I goed → I went"],
            }
        ],
        "vocabulary": [{"term": "résumé", "meaning": "currículum", "example": "I sent my résumé."}],
        "progress": {
            "add_goals": ["Talk about past jobs"],
            "close_goals": [{"id": "g1", "status": "done"}],
            "focus": "Irregular past forms",
            "advice": ["Say the past form aloud first."],
        },
        "verdicts": [
            {"item": "past-simple-irregular/1/2", "correct": False, "explanation": "go → went"}
        ],
        "requests": ["Exercises on irregular verbs"],
    }

    answer = parse_json_answer(f"```json\n{json.dumps(full)}\n```", NotesAnswer)

    assert answer.mistakes == [
        MistakeAnswer(
            key="past-simple-irregular",
            label="Pasado simple irregular",
            examples=["I goed → I went"],
        )
    ]
    assert answer.progress.add_goals == ["Talk about past jobs"]
    assert answer.progress.close_goals == [GoalClose(id="g1", status="done")]
    assert answer.verdicts == [
        VerdictAnswer(item="past-simple-irregular/1/2", correct=False, explanation="go → went")
    ]
    assert answer.requests == ["Exercises on irregular verbs"]


def test_answers_ignore_extra_fields() -> None:
    """A model that adds a field it was not asked for is still usable. The spec's planning call
    returns a slug too; `MaterialPlan` has none, so it must be ignored, not rejected."""
    notes = NotesAnswer.model_validate(
        MINIMAL_NOTES | {"mood": "happy", "mistakes": [MISTAKE | {"severity": 3}]}
    )
    plan = MaterialPlan.model_validate(
        {"kind": "guide", "title": "Interview phrases", "category": "interviews", "slug": "x"}
    )

    assert notes.mistakes == [MistakeAnswer.model_validate(MISTAKE)]
    assert plan.category == "interviews"


@pytest.mark.parametrize("kind", ["exercises", "guide"])
def test_material_plan_kinds(kind: str) -> None:
    plan = MaterialPlan.model_validate({"kind": kind, "title": "Irregular verbs"})

    assert plan.kind == kind
    assert (plan.key, plan.category, plan.outline) == (None, None, [])
    with pytest.raises(ValidationError):
        MaterialPlan.model_validate({"kind": "video", "title": "Irregular verbs"})


@pytest.mark.parametrize(
    "overrides",
    [
        pytest.param({"title": ""}, id="empty-title"),
        pytest.param({"title": "t" * 121}, id="title-over-120"),
        pytest.param({"outline": ["section"] * 13}, id="outline-over-12"),
    ],
)
def test_material_plan_limits(overrides: dict[str, object]) -> None:
    base: dict[str, object] = {"kind": "guide", "title": "Interview phrases", "category": "x"}
    MaterialPlan.model_validate(base | {"title": "t" * 120, "outline": ["section"] * 12})
    with pytest.raises(ValidationError):
        MaterialPlan.model_validate(base | overrides)


# ---------------------------------------------------------------- the retry


def test_retry_messages_appends_problem() -> None:
    asked = (ChatMessage("system", "Take notes."), ChatMessage("user", TRANSCRIPT))
    raw = '{"title": "", "summary": "S", "topic": "x"}'
    problem = "title: String should have at least 1 character"

    messages = retry_messages(asked, raw, problem)

    assert messages[-1].role == "user"
    assert problem in messages[-1].content
    assert messages == [
        *asked,
        ChatMessage("assistant", raw),
        ChatMessage(
            "user",
            f"That answer could not be used: {problem}. "
            "Reply again with JSON only, in exactly the shape asked for.",
        ),
    ]
    assert asked == (ChatMessage("system", "Take notes."), ChatMessage("user", TRANSCRIPT))


def test_retry_messages_leave_the_first_attempt_alone() -> None:
    """The retry builds a new list: the messages of the first attempt are not changed."""
    asked = _notes()
    before = list(asked)

    retry_messages(asked, "not json", "The answer has no JSON object.")

    assert asked == before


# ---------------------------------------------------------------- audit: shapes the schemas read

EXERCISES_MIN_ITEMS = 5


def _shape(messages: list[ChatMessage]) -> object:
    """The JSON shape a prompt asks for, as the model sees it (placeholders and all)."""
    (prompt,) = [message.content for message in messages if JSON_ONLY in message.content]
    return json.loads(prompt.split(JSON_ONLY, 1)[1])


def _fill(value: object, pick: int) -> object:
    """What a model that follows the shape writes: an enumeration such as `"done|dropped"`
    becomes one of its options; every other placeholder is kept as the string it is."""
    if isinstance(value, dict):
        return {key: _fill(item, pick) for key, item in value.items()}
    if isinstance(value, list):
        return [_fill(item, pick) for item in value]
    if isinstance(value, str) and "|" in value and " " not in value:
        return value.split("|")[pick]
    return value


def _paths(value: object, at: tuple[str, ...] = ()) -> set[tuple[str, ...]]:
    """Every key path in a JSON value, lists collapsed to `[]`."""
    if isinstance(value, dict):
        return {
            path
            for key, item in value.items()
            for path in {(*at, str(key)), *_paths(item, (*at, str(key)))}
        }
    if isinstance(value, list):
        return {path for item in value for path in _paths(item, (*at, "[]"))}
    return set()


@pytest.mark.parametrize("pick", [0, 1], ids=["first-option", "second-option"])
@pytest.mark.parametrize(
    ("build", "model"),
    [
        pytest.param(_notes, NotesAnswer, id="notes"),
        pytest.param(_plan, MaterialPlan, id="plan"),
        pytest.param(_exercises, ExerciseSet, id="exercises"),
    ],
)
def test_each_shape_filled_in_is_a_valid_answer(
    build: Callable[[], list[ChatMessage]], model: type[BaseModel], pick: int
) -> None:
    """Copy the shape a prompt shows, fill it in as a model would, and it parses into the
    matching schema, with every field of the shape read: a field the schema ignores (extra
    fields are dropped silently) would be work the model does for nothing, or lost."""
    shape = _shape(build())
    answer = _fill(shape, pick)
    if model is ExerciseSet:  # "five to ten items": a model writes at least five
        assert isinstance(answer, dict)
        answer["items"] = answer["items"] * EXERCISES_MIN_ITEMS

    parsed = parse_json_answer(json.dumps(answer, ensure_ascii=False), model)

    assert _paths(parsed.model_dump(mode="json", exclude_unset=True)) == _paths(answer)


def test_the_shapes_name_the_choices_the_schemas_accept() -> None:
    """`close_goals[].status` and `kind`: every option the shape offers is one the schema
    takes, so neither choice costs a retry."""
    notes_shape = _shape(_notes())
    plan_shape = _shape(_plan())
    assert isinstance(notes_shape, dict)
    assert isinstance(plan_shape, dict)

    statuses = notes_shape["progress"]["close_goals"][0]["status"].split("|")
    kinds = plan_shape["kind"].split("|")

    assert sorted(statuses) == ["done", "dropped"]
    assert sorted(kinds) == ["exercises", "guide"]
    for status in statuses:
        GoalClose(id="g1", status=status)
    for kind in kinds:
        MaterialPlan(kind=kind, title="T")


# ---------------------------------------------------------------- audit: what the model must hear

# The caps `NotesAnswer` enforces on lists. A model is only held to a cap it is told: an answer
# past one fails validation whole (the summary, the verdicts, the requests with it), costs a
# retry, and a small local model that misses it twice leaves the note pending.
NOTES_LIST_CAPS = [
    pytest.param("mistakes", r"\b(ten|10)\b", id="mistakes-at-most-10"),
    pytest.param("vocabulary", r"\b(fifteen|15)\b", id="vocabulary-at-most-15"),
    pytest.param("requests", r"\b(five|5)\b", id="requests-at-most-5"),
    pytest.param("progress", r"\b(two|2)\b", id="new-goals-at-most-2"),
    pytest.param("progress", r"\b(five|5)\b", id="advice-at-most-5"),
]


@pytest.mark.parametrize(("field", "cap"), NOTES_LIST_CAPS)
def test_notes_prompt_states_each_list_cap(field: str, cap: str) -> None:
    (system,) = [message.content for message in _notes() if message.role == "system"]
    (rule,) = [line for line in system.splitlines() if line.startswith(f"- {field}:")]

    assert re.search(cap, rule), rule


def test_notes_system_prompt_depends_on_the_profile_alone() -> None:
    """The conversation, keys, progress and items go in the user message: the long system
    prompt is the same for every pass of a learner, so a provider can reuse its prefix."""
    first = _notes()[0]
    other = notes_messages(
        transcript="**You:** Something else entirely.",
        profile=B1_NATIVE,
        native_language="es",
        known_keys=[],
        progress=None,
        to_check=[],
        today=date(2027, 1, 1),
    )[0]

    assert first.role == other.role == "system"
    assert first == other


def test_notes_messages_show_closed_goals_with_their_status() -> None:
    """A goal the learner closed is shown closed, so the model neither closes it again nor
    proposes it as new."""
    progress = PROGRESS.model_copy(
        update={
            "goals": [
                *PROGRESS.goals,
                Goal(id="g2", title="Order food", status="done", since=date(2026, 11, 1)),
            ]
        }
    )

    text = _text(_notes(progress=progress))

    assert "id: g2" in text
    assert "status: done" in text


def test_notes_messages_show_every_accepted_answer() -> None:
    record = RECORD.model_copy(update={"answers": ["went", "had gone"]})

    text = _text(_notes(to_check=[FilledItem(record=record, answer="goed")]))

    assert "went / had gone | goed" in text


def test_exercises_without_a_label_name_the_key() -> None:
    """A key read from a hand-edited note may have no label: the key itself names it."""
    messages = exercises_messages(
        key="past-simple-irregular",
        label="",
        examples=[],
        profile=B1_NATIVE,
        native_language="es",
        request=None,
    )

    assert "The mistake to practise: past-simple-irregular" in _text(messages)


def test_a_guide_without_an_outline_still_asks_for_one() -> None:
    plan = GUIDE_PLAN.model_copy(update={"outline": []})

    text = _text(guide_messages(plan=plan, profile=C1_ENGLISH, native_language="es", request=None))

    assert f"# {plan.title}" in text
    assert "English" in text
    assert "None" not in text


def test_plan_messages_with_nothing_known_or_deleted() -> None:
    messages = plan_messages(
        request="A guide to phrasal verbs",
        profile=C1_ENGLISH,
        native_language="es",
        known_keys=[],
        avoid=[],
    )

    assert "A guide to phrasal verbs" in _text(messages)
    assert JSON_ONLY in messages[0].content


# ---------------------------------------------------------------- audit: `$` and braces in values

# `string.Template` reads `$name`, `${name}` and `$$` in the template only: values with them must
# reach the model as written (a price, a learner typing "$", a heading with braces), never
# raise KeyError/ValueError, and never be read as another placeholder.
TRICKY = "it costs $5, ${level} or $$ {0} {title} $"


def _tricky_builders() -> dict[str, list[ChatMessage]]:
    record = RECORD.model_copy(update={"prompt": f"{TRICKY} ____", "answers": [TRICKY]})
    progress = ProgressData.model_validate(
        {"goals": [{"id": "g1", "title": TRICKY}], "focus": TRICKY, "advice": [TRICKY]}
        | {"note": TRICKY}  # the learner's own front matter, shown as it is
    )
    plan = MaterialPlan(kind="guide", title=TRICKY, category=TRICKY, outline=[TRICKY])
    return {
        "notes": notes_messages(
            transcript=TRICKY,
            profile=B1_NATIVE,
            native_language="es",
            known_keys=[KeyCount(key="dollar-sign", label=TRICKY, sessions=1, examples=())],
            progress=progress,
            to_check=[FilledItem(record=record, answer=TRICKY)],
            today=TODAY,
        ),
        "plan": plan_messages(
            request=TRICKY,
            profile=B1_NATIVE,
            native_language="es",
            known_keys=[KeyCount(key="dollar-sign", label=TRICKY, sessions=1, examples=())],
            avoid=[TRICKY],
        ),
        "exercises": exercises_messages(
            key="dollar-sign",
            label=TRICKY,
            examples=[TRICKY],
            profile=B1_NATIVE,
            native_language="es",
            request=TRICKY,
        ),
        "guide": guide_messages(plan=plan, profile=B1_NATIVE, native_language="es", request=TRICKY),
        "retry": retry_messages([], TRICKY, f"{TRICKY} is wrong"),
    }


@pytest.mark.parametrize("name", ["notes", "plan", "exercises", "guide", "retry"])
def test_dollars_and_braces_in_values_reach_the_model_as_written(name: str) -> None:
    messages = _tricky_builders()[name]
    text = _text(messages)

    assert TRICKY in text
    assert "$" not in text.replace(TRICKY, "")  # no placeholder left unfilled


def test_notes_messages_show_every_dollar_value_in_place() -> None:
    """Transcript, label, goal title, focus, advice, the learner's own front matter, the item's
    prompt, accepted answer and the learner's answer: none loses or expands its `$`."""
    (user,) = [m.content for m in _tricky_builders()["notes"] if m.role == "user"]

    assert user.count(TRICKY) >= 9


def test_the_guide_title_keeps_its_dollars_in_the_heading() -> None:
    (system,) = [m.content for m in _tricky_builders()["guide"] if m.role == "system"]

    assert f'start with "# {TRICKY}"' in system


# ---------------------------------------------------------------- audit: the retry's full stop


@pytest.mark.parametrize(
    ("problem", "said"),
    [
        pytest.param(
            "The answer has no JSON object.", "The answer has no JSON object", id="full-stop"
        ),
        pytest.param(
            "The JSON is nested too deeply. ", "The JSON is nested too deeply", id="space"
        ),
        pytest.param(
            "title: String should have at least 1 character",
            "title: String should have at least 1 character",
            id="no-full-stop",
        ),
        pytest.param(
            "mistakes: List should have at most 10 items after validation, not 11 "
            "(and 2 more problems)",
            "mistakes: List should have at most 10 items after validation, not 11 "
            "(and 2 more problems)",
            id="ends-with-a-bracket",
        ),
    ],
)
def test_retry_says_the_problem_with_one_full_stop(problem: str, said: str) -> None:
    """Ruling (Task 5): a problem's own final full stop is dropped, so the retry never reads
    "object.. Reply"."""
    retry = retry_messages([], "{}", problem)[-1].content

    assert retry == (
        f"That answer could not be used: {said}. "
        "Reply again with JSON only, in exactly the shape asked for."
    )
    assert ".." not in retry


@pytest.mark.parametrize(
    "raw",
    [
        pytest.param("I could not find anything to note.", id="no-object"),
        pytest.param("{'title': 'T'}", id="not-json"),
        pytest.param('{"title": "", "summary": "S", "topic": "x"}', id="invalid"),
        pytest.param(json.dumps(MINIMAL_NOTES | {"mistakes": [MISTAKE] * 11}), id="past-a-cap"),
    ],
)
def test_retry_quotes_what_the_parser_found(raw: str) -> None:
    """What `parse_json_answer` says goes into the retry, once, with no doubled full stop."""
    with pytest.raises(AnswerParseError) as caught:
        parse_json_answer(raw, NotesAnswer)
    problem = str(caught.value)

    messages = retry_messages(_notes(), raw, problem)

    assert messages[-2] == ChatMessage("assistant", raw)
    assert problem.rstrip(".") in messages[-1].content
    assert ".." not in messages[-1].content


# ---------------------------------------------------------------- the check prompt (library)
#
# Spec "Exercises in reading mode" and "The note-taker: check jobs": "Check answers" sends the
# filled, unjudged items of one file to the Notes model, and only those. Same item lines and
# same verdict shape as the Notes prompt, explanations in the learner's explanation language,
# and only the verdicts back. `CheckAnswer` and `check_messages` are imported inside these
# tests, so a missing name fails them and not the rest of this file.

FILLED_2 = FilledItem(
    record=ExerciseItemRecord(
        id="past-simple-irregular/1/3",
        path="exercises/past-simple-irregular.md",
        set=1,
        number=3,
        prompt="She ____ (buy) a new phone last week.",
        answers=["bought", "has bought"],
    ),
    answer="buyed",
)


def _check(
    *, profile: LearnerProfile = B1_NATIVE, to_check: list[FilledItem] | None = None
) -> list[ChatMessage]:
    from vt_api.teacher.notebook import check_messages

    return check_messages(
        profile=profile,
        native_language="es",
        to_check=[FILLED, FILLED_2] if to_check is None else to_check,
    )


def test_check_messages_list_items_and_ask_json() -> None:
    messages = _check()
    text = _text(messages)

    # One line per item, as in the Notes prompt, every accepted answer shown.
    first = "past-simple-irregular/1/2 | Last summer we ____ (go) to the beach. | went | gone"
    second = (
        "past-simple-irregular/1/3 | She ____ (buy) a new phone last week. | "
        "bought / has bought | buyed"
    )
    assert first in text
    assert second in text
    assert text.index(first) < text.index(second)
    assert explanation_language(B1_NATIVE, "es") in text

    # Only the verdicts, in the Notes prompt's verdict shape, after the shared JSON wording.
    shape = _shape(messages)  # exactly one message says `JSON_ONLY`
    notes_shape = _shape(_notes())
    assert isinstance(shape, dict)
    assert isinstance(notes_shape, dict)
    assert list(shape) == ["verdicts"]
    assert shape["verdicts"] == notes_shape["verdicts"]


def test_check_explanations_follow_the_profile() -> None:
    native = _text(_check())
    english = _text(_check(profile=C1_ENGLISH))

    assert explanation_language(B1_NATIVE, "es") in native
    assert explanation_language(B1_NATIVE, "es") not in english
    assert explanation_language(C1_ENGLISH, "es") in english


def test_check_system_prompt_depends_on_the_profile_alone() -> None:
    """The items go in the user message: the system prompt is the same for every check of a
    learner, so a provider can reuse its prefix."""
    first = _check()[0]
    other = _check(to_check=[FILLED_2])[0]

    assert first.role == other.role == "system"
    assert first == other
    assert "past-simple-irregular/1/2" not in first.content


def test_the_check_shape_filled_in_is_a_valid_answer() -> None:
    """A model that copies the shape and fills it in gives a valid `CheckAnswer`, every field of
    the shape read."""
    from vt_api.teacher.notebook import CheckAnswer

    answer = _fill(_shape(_check()), 0)

    parsed = parse_json_answer(json.dumps(answer, ensure_ascii=False), CheckAnswer)

    assert _paths(parsed.model_dump(mode="json", exclude_unset=True)) == _paths(answer)


def test_check_answer_null_verdicts_are_empty() -> None:
    """Small models often write `null` for "nothing": not worth a retry."""
    from vt_api.teacher.notebook import CheckAnswer

    assert CheckAnswer.model_validate({"verdicts": None}).verdicts == []
    assert parse_json_answer('{"verdicts": null}', CheckAnswer).verdicts == []


def test_a_full_check_answer_parses() -> None:
    """Fenced, with a field nobody asked for and a verdict without an explanation."""
    from vt_api.teacher.notebook import CheckAnswer

    full = {
        "verdicts": [
            {"item": "past-simple-irregular/1/2", "correct": False, "explanation": "go → went"},
            {"item": "past-simple-irregular/1/3", "correct": True},
        ],
        "mood": "happy",
    }

    answer = parse_json_answer(f"```json\n{json.dumps(full)}\n```", CheckAnswer)

    assert answer.verdicts == [
        VerdictAnswer(item="past-simple-irregular/1/2", correct=False, explanation="go → went"),
        VerdictAnswer(item="past-simple-irregular/1/3", correct=True, explanation=""),
    ]


def test_check_lists_the_items_as_the_notes_prompt_does() -> None:
    """ "The same item list format": the same header naming the columns, then the same line per
    item, so the model (and whoever reads the prompts) meets one format."""
    items = [FILLED, FILLED_2]
    user = _notes(to_check=items)[-1].content
    block = user[user.index("Exercise items to check") :].split("\n\n", 1)[0]
    assert block.count("\n") == len(items)  # the header, then one line per item

    assert block in _text(_check(to_check=items))
