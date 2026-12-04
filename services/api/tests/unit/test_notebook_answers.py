"""The note-taker's JSON answers: parsed leniently, validated strictly.

Spec: "Constraints", the chat model port.

Every failure is an `AnswerParseError` whose message is one line under 300 characters naming the
first problem: the retry prompt quotes it back to the model.
"""

import json

import pytest
from pydantic import BaseModel, model_validator

from vt_api.domain.notebook.answers import AnswerParseError, parse_json_answer


class _Item(BaseModel):
    answer: str


class _Answer(BaseModel):
    title: str
    count: int
    items: list[_Item] = []


BARE = '{"title": "Práctica", "count": 2}'
EXPECTED = _Answer(title="Práctica", count=2)


def _assert_short_line(error: AnswerParseError) -> str:
    message = str(error)
    assert message
    assert "\n" not in message
    assert len(message) < 300
    return message


@pytest.mark.parametrize(
    "raw",
    [
        BARE,
        f"```json\n{BARE}\n```",
        f"```\n{BARE}\n```\n",
        f"Sure! Here is the JSON you asked for: {BARE} Let me know if you need more.",
        f"Here it is:\n\n```json\n{BARE}\n```\n\nHope it helps.",
        '{"title": "a } and { inside", "count": 2}',
    ],
    ids=["bare", "fenced", "fenced-no-language", "prose", "prose-and-fence", "braces-in-text"],
)
def test_parse_json_answer_tolerates_wrapping(raw: str) -> None:
    answer = parse_json_answer(raw, _Answer)

    assert isinstance(answer, _Answer)
    assert answer.count == 2
    if raw.startswith('{"title": "a }'):
        assert answer.title == "a } and { inside"
    else:
        assert answer == EXPECTED


def test_parse_json_answer_validates_nested_models() -> None:
    raw = json.dumps({"title": "T", "count": 1, "items": [{"answer": "went"}]})

    assert parse_json_answer(raw, _Answer).items == [_Item(answer="went")]


@pytest.mark.parametrize("raw", ["nothing", "", "}{", "```json\n```"])
def test_parse_json_answer_without_an_object_fails(raw: str) -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Answer)

    assert isinstance(error.value, ValueError)
    _assert_short_line(error.value)


def test_parse_json_answer_names_a_missing_field() -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer('{"title": "T"}', _Answer)

    assert "count" in _assert_short_line(error.value)


def test_parse_json_answer_names_a_nested_missing_field() -> None:
    raw = json.dumps({"title": "T", "count": 1, "items": [{"answer": "went"}, {}]})

    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Answer)

    assert "answer" in _assert_short_line(error.value)


@pytest.mark.parametrize(
    "raw",
    [
        '{"title": "T", "count": }',
        '{"title": "T", "count": 2,}',
        "{'title': 'T', 'count': 2}",
        '{"title": "T", "count": "two\\nlines\\nof\\ntext"}',
        '{"title": "T", "count": "' + "x" * 2000 + '"}',
        json.dumps({"title": "T", "count": 1, "items": [{"wrong": i} for i in range(200)]}),
        "{" + "\n" * 50 + "}",
    ],
    ids=[
        "missing-value",
        "trailing-comma",
        "single-quotes",
        "newlines-in-bad-value",
        "huge-bad-value",
        "many-errors",
        "empty-lines",
    ],
)
def test_every_failure_is_one_short_line(raw: str) -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Answer)

    _assert_short_line(error.value)


# ---------------------------------------------------------------- audit: edge cases


def test_an_unclosed_fence_still_parses() -> None:
    # A model cut off by its token limit, or one that never closes the fence.
    assert parse_json_answer(f"```json\n{BARE}\n", _Answer) == EXPECTED


def test_parse_json_answer_ignores_extra_fields_unless_the_model_forbids_them() -> None:
    assert parse_json_answer('{"title": "Práctica", "count": 2, "mood": "x"}', _Answer) == EXPECTED


def test_the_message_names_a_badly_typed_field() -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer('{"title": "T", "count": "two"}', _Answer)

    message = _assert_short_line(error.value)
    assert message.startswith("count")


def test_the_message_names_the_first_problem_and_counts_the_rest() -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer('{"title": 5}', _Answer)

    message = _assert_short_line(error.value)
    assert message.startswith("title")
    assert "1 more" in message


@pytest.mark.parametrize(
    "raw",
    [
        f"{BARE}\n{BARE}",
        '{"title": "T", "count": NaN}',
        '{"title": "T" "count": 2}',
    ],
    ids=["two-objects", "nan", "missing-comma"],
)
def test_more_malformed_answers_fail_with_one_short_line(raw: str) -> None:
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Answer)

    _assert_short_line(error.value)


@pytest.mark.parametrize(
    "raw",
    [
        # A small model stuck repeating a digit, then closing the object.
        '{"title": "T", "count": 1' + "0" * 5_000 + "}",
        # A small model stuck opening arrays; json's decoder overflows its stack on the way down.
        '{"title": "T", "count": 1, "items": ' + "[" * 500_000 + "]" * 500_000 + "}",
    ],
    ids=["number-past-int-digit-limit", "deep-nesting"],
)
def test_degenerate_answers_still_raise_answer_parse_error(raw: str) -> None:
    # Task brief: "Every failure raises `AnswerParseError`". The retry in Task 5 catches only
    # that; a bare ValueError or RecursionError would fail the job without a retry.
    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Answer)

    _assert_short_line(error.value)


class _Strip(BaseModel):
    """A model that trims every string, nested or not, before validating (as an answer model
    may). Its walk is plain Python recursion."""

    data: object

    @model_validator(mode="before")
    @classmethod
    def _strip(cls, value: object) -> object:
        def walk(node: object) -> object:
            if isinstance(node, str):
                return node.strip()
            if isinstance(node, list):
                return [walk(item) for item in node]
            if isinstance(node, dict):
                return {key: walk(item) for key, item in node.items()}
            return node

        return walk(value)


def test_a_validator_that_recurses_too_deep_still_raises_answer_parse_error() -> None:
    # Deep enough for Python's recursion limit, shallow enough for json's decoder.
    raw = '{"data": ' + "[" * 5_000 + "]" * 5_000 + "}"

    with pytest.raises(AnswerParseError) as error:
        parse_json_answer(raw, _Strip)

    assert "nested" in _assert_short_line(error.value)


def test_a_shallow_answer_passes_through_the_same_validator() -> None:
    assert parse_json_answer('{"data": [" went ", {"a": " x "}]}', _Strip).data == [
        "went",
        {"a": "x"},
    ]
