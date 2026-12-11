"""Record `lax.json`: pydantic 2.14.1's lax validation as the Python api runs it over
`.tutor/state.json` (`vt_api.domain.notebook.state`), the models' JSON answers
(`vt_api.domain.notebook.answers.parse_json_answer`), and front matter values (YAML read by
`frontmatter._safe_load`), for `services/api/tests/notebook_state.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_lax.py

The sections:
- `versions`: pydantic's and Python's.
- `state`: `state.json` texts and what `parse_state` makes of them: `dump`, `dump_state` of the
  state read; or `error`, `str()` of its `StateError`, with the first validation error's `loc`,
  `type` and `msg` and the error count where the schema refused it; or `escaped`, the class of the
  exception Python let out (`ValueError` for an integer past 4300 digits, `RecursionError` for
  nesting its `json` cannot read). `rust_refuses` marks the texts Rust refuses where Python read
  them: nesting past 1000 levels (the Rust JSON reader's limit) and an integer past `i64` (the
  state's fields are `i64`). They are a `StateError` there, whose text is not pinned (ruling).
- `answers`: model answers, each read by `parse_json_answer(raw, model)` for one of `MODELS`:
  `value`, the model's value (below), or `error`, `str()` of the `AnswerParseError`.
- `json_errors`: one text for each message Python's `json.loads` raises, each read by both
  `parse_state` and `parse_json_answer(text, _Answer)`.
- `yaml`: front matter values: the YAML, read by `_safe_load`, then `model.model_validate`:
  `value`, or `errors`, every error's `loc`, `type` and `msg` in pydantic's order.

- `audit_state` and `audit_yaml`: the audit's cases, as `state` and `yaml` (and the audit's
  answers end `answers`).

A model's value is `model_dump()`, with a date as `{"date": "YYYY-MM-DD"}` and a datetime as
`{"datetime": isoformat()}`.
"""

import json
import random
import sys
from datetime import date, datetime
from pathlib import Path
from typing import Annotated, Any, Literal

import pydantic
from pydantic import BaseModel, ConfigDict, Field, StringConstraints, ValidationError

from vt_api.domain.notebook.answers import AnswerParseError, parse_json_answer
from vt_api.domain.notebook.frontmatter import _safe_load
from vt_api.domain.notebook.state import NotebookState, StateError, dump_state, parse_state
from vt_api.teacher.notebook import CheckAnswer, MaterialPlan, NotesAnswer

OUTPUT = Path(__file__).with_name("lax.json")

# ---------------------------------------------------------------- the models


class _Item(BaseModel):
    answer: str


class _Answer(BaseModel):
    """`test_notebook_answers.py`'s model."""

    title: str
    count: int
    items: list[_Item] = []


class _Wide(BaseModel):
    """Every reader of `pydantic_lax` once."""

    name: Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=10)]
    flag: bool
    count: int = 0
    when: date
    at: datetime | None = None
    kind: Literal["exercises", "guide"] = "exercises"
    tags: list[str] | None = None
    scores: list[int] = Field([0], min_length=1, max_length=3)


class _Forbid(BaseModel):
    model_config = ConfigDict(extra="forbid")

    id: str
    n: int = 0


class _Allow(BaseModel):
    model_config = ConfigDict(extra="allow")

    id: str


MODELS: dict[str, type[BaseModel]] = {
    "_Answer": _Answer,
    "_Wide": _Wide,
    "_Forbid": _Forbid,
    "_Allow": _Allow,
    "NotesAnswer": NotesAnswer,
    "CheckAnswer": CheckAnswer,
    "MaterialPlan": MaterialPlan,
}

# ---------------------------------------------------------------- the state corpus

ITEM = (
    '{"id": "a/1/1", "path": "exercises/a.md", "set": 1, "number": 1, "prompt": "p",'
    ' "answers": ["x"]'
)
CREATED = '{"path": "exercises/a.md", "kind": "exercises", "key": "a", "created": "2026-12-01"'
REQUEST = '{"id": "r1", "text": "x", "source": "api"'


def _item(extra: str) -> str:
    return '{"version": 1, "items": [' + ITEM + extra + "}]}"


def _created(extra: str) -> str:
    return '{"version": 1, "created": [' + CREATED + extra + "}]}"


def _created_on(value: str) -> str:
    return (
        '{"created": [{"path": "exercises/a.md", "kind": "exercises", "key": "a", "created": '
        + value
        + "}]}"
    )


def _request(extra: str) -> str:
    return '{"version": 1, "requests": [' + REQUEST + extra + "}]}"


def _big_state(size: int) -> str:
    created = [
        {"path": f"exercises/e{n}.md", "kind": "exercises", "key": f"e{n}", "created": "2026-12-01"}
        for n in range(size)
    ]
    items = [
        {
            "id": f"e{n}/1/1",
            "path": f"exercises/e{n}.md",
            "set": 1,
            "number": n,
            "prompt": "Yesterday I ____ (go).",
            "answers": ["went"],
            "verdict": None if n % 3 else "right",
        }
        for n in range(size)
    ]
    return json.dumps({"version": 1, "created": created, "items": items})


# (name, text, whether Rust refuses it where Python read it: see `rust_refuses` above)
STATE: list[tuple[str, str, bool]] = [
    # test_notebook_state.py's
    ("empty", "", False),
    ("a list", "[]", False),
    ("null", "null", False),
    ("a string", '"state"', False),
    ("unclosed", '{"version": 1', False),
    ("created a string", '{"version": 1, "created": "exercises/a.md"}', False),
    ("kind poem", _created("").replace('"exercises", "key"', '"poem", "key"'), False),
    ("source email", _request("").replace('"api"', '"email"'), False),
    ("verdict maybe", _item(', "verdict": "maybe"'), False),
    ("empty object", "{}", False),
    ("version only", '{"version": 1}', False),
    ("spaces around", '  {"version": 1}\n\n', False),
    ("unknown key", '{"version": 1, "future_key": true}', False),
    ("version as text", '{"version": "1"}', False),
    ("version 0", '{"version": 0}', False),
    ("bad date", _created("").replace('"2026-12-01"', '"yesterday"'), False),
    # versions
    ("version 2", '{"version": 2}', False),
    ("version 1.0", '{"version": 1.0}', False),
    ("version true", '{"version": true}', False),
    ("version null", '{"version": null}', False),
    ("version 1.5", '{"version": 1.5}', False),
    # strings for ints, floats, booleans
    ("set as text", _item("").replace('"set": 1', '"set": "2"'), False),
    ("number with spaces", _item("").replace('"number": 1', '"number": " 3 "'), False),
    ("set with underscores", _item("").replace('"set": 1', '"set": "1_0"'), False),
    ("set as text 2.0", _item("").replace('"set": 1', '"set": "2.0"'), False),
    ("set as text x", _item("").replace('"set": 1', '"set": "x"'), False),
    ("set 2.0", _item("").replace('"set": 1', '"set": 2.0'), False),
    ("set 2.5", _item("").replace('"set": 1', '"set": 2.5'), False),
    ("set 1e2", _item("").replace('"set": 1', '"set": 1e2'), False),
    ("set NaN", _item("").replace('"set": 1', '"set": NaN'), False),
    ("set Infinity", _item("").replace('"set": 1', '"set": -Infinity'), False),
    ("set true", _item("").replace('"set": 1', '"set": true'), False),
    ("number false", _item("").replace('"number": 1', '"number": false'), False),
    ("set null", _item("").replace('"set": 1', '"set": null'), False),
    ("set a list", _item("").replace('"set": 1', '"set": [1]'), False),
    ("attempts as text", _request(', "attempts": "2"'), False),
    ("attempts 1e1", _request(', "attempts": 1e1'), False),
    ("attempts true", _request(', "attempts": true'), False),
    ("attempts negative", _request(', "attempts": -3'), False),
    # strings
    ("prompt an int", _item("").replace('"prompt": "p"', '"prompt": 5'), False),
    ("prompt null", _item("").replace('"prompt": "p"', '"prompt": null'), False),
    ("answers a string", _item("").replace('["x"]', '"x"'), False),
    ("answers holding an int", _item("").replace('["x"]', '["x", 2, null]'), False),
    ("answers empty", _item("").replace('["x"]', "[]"), False),
    ("error null", _request(', "error": null'), False),
    ("error an int", _request(', "error": 503'), False),
    ("agent advice null", '{"agent_advice": null}', False),
    ("agent advice empty", '{"agent_advice": []}', False),
    ("agent advice a string", '{"agent_advice": "a"}', False),
    ("agent advice holding an int", '{"agent_advice": ["a", 1]}', False),
    ("agent focus an int", '{"agent_focus": 1}', False),
    ("agent focus empty", '{"agent_focus": ""}', False),
    (
        "text to keep",
        '{"agent_focus": "a\\"b\\\\c\\n\\t\\u0001\\u00e9\\ud83d\\ude00\\u2028\\u007f\\u00a0'
        '«false friends»", "agent_advice": ["\\u0000", "\\/", "x\\u001fy"]}',
        False,
    ),
    # dates
    ("created at midnight", _created_on('"2026-12-01T00:00:00"'), False),
    ("created with a time", _created_on('"2026-12-01T10:00:00"'), False),
    ("created at an aware midnight", _created_on('"2026-12-01T00:00:00+05:00"'), False),
    ("created at a utc midnight", _created_on('"2026-12-01T00:00:00Z"'), False),
    ("created a timestamp", _created_on("1764547200"), False),
    ("created a timestamp past midnight", _created_on("1764547201"), False),
    ("created a timestamp as text", _created_on('"1764547200"'), False),
    ("created a float timestamp", _created_on("1764547200.0"), False),
    ("created month 13", _created_on('"2026-13-01"'), False),
    ("created day 30 of february", _created_on('"2026-02-30"'), False),
    ("created with slashes", _created_on('"2026/12/01"'), False),
    ("created empty", _created_on('""'), False),
    ("created null", _created_on("null"), False),
    ("created true", _created_on("true"), False),
    ("created compact", _created_on('"20261201"'), False),
    ("created a short year", _created_on('"26-12-01"'), False),
    ("created missing", '{"created": [{"path": "a", "kind": "guide", "key": "a"}]}', False),
    # extra keys
    ("extra key in an item", _item(', "extra": 1'), False),
    ("extra key in a request", _request(', "tries": 1'), False),
    ("extra keys everywhere", '{"x": 1, "created": [{"y": 2}], "z": 3}', False),
    ("many problems", '{"items": [{}, {}, {"set": "x"}], "failed": [1, 2]}', False),
    ("failed missing error", '{"failed": [{"id": "r0", "text": "t"}]}', False),
    ("requests verdict", _request(', "verdict": "right"'), False),
    ("verdict right", _item(', "verdict": "right"'), False),
    ("verdict null", _item(', "verdict": null'), False),
    ("verdict capitalised", _item(', "verdict": "Right"'), False),
    ("kind guide", _created("").replace('"exercises", "key"', '"guide", "key"'), False),
    ("duplicate keys", '{"agent_focus": "a", "agent_focus": "b"}', False),
    ("a bom first", chr(0xFEFF) + '{"version": 1}', False),
    # deep or huge
    ("nesting 500", '{"created": ' + "[" * 500 + "]" * 500 + "}", False),
    ("nesting 1001", '{"created": ' + "[" * 1001 + "]" * 1001 + "}", True),
    ("set at the largest i64", _item("").replace('"set": 1', '"set": 9223372036854775807'), False),
    (
        "set at the smallest i64",
        _item("").replace('"set": 1', '"set": -9223372036854775808'),
        False,
    ),
    ("set past i64", _item("").replace('"set": 1', '"set": 9223372036854775808'), True),
    ("int of 4300 digits", _item("").replace('"set": 1', '"set": ' + "1" * 4300), True),
    ("int of 4301 digits", _item("").replace('"set": 1', '"set": ' + "1" * 4301), True),
    ("a large state", _big_state(150), False),
]

# ---------------------------------------------------------------- the answers corpus

BARE = '{"title": "Práctica", "count": 2}'

ANSWERS: list[tuple[str, str, str]] = [
    # test_notebook_answers.py's
    ("bare", "_Answer", BARE),
    ("fenced", "_Answer", f"```json\n{BARE}\n```"),
    ("fenced without a language", "_Answer", f"```\n{BARE}\n```\n"),
    ("prose", "_Answer", f"Sure! Here is the JSON you asked for: {BARE} Let me know."),
    ("prose and fence", "_Answer", f"Here it is:\n\n```json\n{BARE}\n```\n\nHope it helps."),
    ("braces in text", "_Answer", '{"title": "a } and { inside", "count": 2}'),
    ("nested", "_Answer", '{"title": "T", "count": 1, "items": [{"answer": "went"}]}'),
    ("nothing", "_Answer", "nothing"),
    ("empty", "_Answer", ""),
    ("closing before opening", "_Answer", "}{"),
    ("empty fence", "_Answer", "```json\n```"),
    ("missing field", "_Answer", '{"title": "T"}'),
    (
        "nested missing field",
        "_Answer",
        '{"title": "T", "count": 1, "items": [{"answer": "went"}, {}]}',
    ),
    ("missing value", "_Answer", '{"title": "T", "count": }'),
    ("trailing comma", "_Answer", '{"title": "T", "count": 2,}'),
    ("single quotes", "_Answer", "{'title': 'T', 'count': 2}"),
    ("newlines in a bad value", "_Answer", '{"title": "T", "count": "two\\nlines\\nof\\ntext"}'),
    ("huge bad value", "_Answer", '{"title": "T", "count": "' + "x" * 2000 + '"}'),
    (
        "many errors",
        "_Answer",
        json.dumps({"title": "T", "count": 1, "items": [{"wrong": i} for i in range(200)]}),
    ),
    ("empty lines", "_Answer", "{" + "\n" * 50 + "}"),
    ("unclosed fence", "_Answer", f"```json\n{BARE}\n"),
    ("extra field", "_Answer", '{"title": "Práctica", "count": 2, "mood": "x"}'),
    ("badly typed", "_Answer", '{"title": "T", "count": "two"}'),
    ("first problem and the rest", "_Answer", '{"title": 5}'),
    ("two objects", "_Answer", f"{BARE}\n{BARE}"),
    ("nan", "_Answer", '{"title": "T", "count": NaN}'),
    ("missing comma", "_Answer", '{"title": "T" "count": 2}'),
    ("number past the digit limit", "_Answer", '{"title": "T", "count": 1' + "0" * 5_000 + "}"),
    # fences
    ("fence in capitals", "_Answer", f"```JSON\n{BARE}\n```"),
    ("fence with a space after the language", "_Answer", f"```json \n{BARE}\n```"),
    ("fence with a file separator", "_Answer", f"```json\x1c\n{BARE}```"),
    ("fence with a no-break space", "_Answer", f"```json\N{NO-BREAK SPACE}{BARE}```"),
    ("fence with a space before the language", "_Answer", f"``` json\n{BARE}\n```"),
    ("fence of yaml", "_Answer", f"```yaml\n{BARE}\n```"),
    ("fence of four", "_Answer", f"````json\n{BARE}\n````"),
    ("first fence without an object", "_Answer", f"```text\nno object\n```\n```json\n{BARE}\n```"),
    ("two fences", "_Answer", '```json\n{"title": "A", "count": 1}```\n```json\n' + BARE + "```"),
    ("fence with digits in the language", "_Answer", f"```json5\n{BARE}\n```"),
    ("fence on one line", "_Answer", f"```{BARE}```"),
    ("braces outside the fence", "_Answer", f"{{ ```json\n{BARE}\n``` }}"),
    # values
    ("count as text", "_Answer", '{"title": "T", "count": "3"}'),
    ("count true", "_Answer", '{"title": "T", "count": true}'),
    ("count 2.0", "_Answer", '{"title": "T", "count": 2.0}'),
    ("count 2.5", "_Answer", '{"title": "T", "count": 2.5}'),
    ("title null", "_Answer", '{"title": null, "count": 1}'),
    ("items null", "_Answer", '{"title": "T", "count": 1, "items": null}'),
    ("items of strings", "_Answer", '{"title": "T", "count": 1, "items": ["went"]}'),
    ("an array", "_Answer", '[{"title": "T", "count": 1}]'),
    # the worker's models: null lists, "true" as a bool, limits
    (
        "notes",
        "NotesAnswer",
        json.dumps(
            {
                "title": "  Past simple  ",
                "summary": "We talked.",
                "topic": "travel",
                "mistakes": [{"key": "past-simple", "label": "Past simple", "examples": ["I go"]}],
                "vocabulary": [{"term": "luggage", "meaning": "bags"}],
                "progress": {"add_goals": ["Use the past"], "focus": "verbs"},
                "verdicts": [{"item": "a/1/1", "correct": "true"}],
                "requests": ["more exercises"],
            }
        ),
    ),
    (
        "notes with null lists",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x",'
        ' "mistakes": null, "vocabulary": null, "verdicts": null, "requests": null}',
    ),
    (
        "notes with a null progress",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x", "progress": null}',
    ),
    ("notes title blank", "NotesAnswer", '{"title": "   ", "summary": "", "topic": "x"}'),
    (
        "notes title long",
        "NotesAnswer",
        '{"title": "' + "t" * 121 + '", "summary": "", "topic": "x"}',
    ),
    (
        "notes title long after stripping",
        "NotesAnswer",
        '{"title": " ' + "t" * 120 + ' ", "summary": "", "topic": "x"}',
    ),
    (
        "notes title stripped of a no-break space",
        "NotesAnswer",
        '{"title": "\\u00a0T\\u3000", "summary": "", "topic": "x"}',
    ),
    (
        "notes title stripped of a file separator",
        "NotesAnswer",
        '{"title": "\\u001cT\\u001c", "summary": "", "topic": "x"}',
    ),
    (
        "notes summary long",
        "NotesAnswer",
        '{"title": "T", "summary": "' + "s" * 601 + '", "topic": "x"}',
    ),
    (
        "notes summary of 600 non-ascii",
        "NotesAnswer",
        '{"title": "T", "summary": "' + "é" * 600 + '", "topic": "x"}',
    ),
    (
        "notes eleven mistakes",
        "NotesAnswer",
        json.dumps(
            {
                "title": "T",
                "summary": "",
                "topic": "x",
                "mistakes": [{"key": f"k{i}", "label": "l"} for i in range(11)],
            }
        ),
    ),
    (
        "notes six requests",
        "NotesAnswer",
        json.dumps(
            {"title": "T", "summary": "", "topic": "x", "requests": [f"r{i}" for i in range(6)]}
        ),
    ),
    (
        "notes six bad examples",
        "NotesAnswer",
        json.dumps(
            {
                "title": "T",
                "summary": "",
                "topic": "x",
                "mistakes": [{"key": "k", "label": "l", "examples": [1, 2, 3, 4, 5, 6]}],
            }
        ),
    ),
    (
        "notes a mistake as text",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x", "mistakes": ["x"]}',
    ),
    (
        "notes three goals",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x", "progress": {"add_goals": ["a", "b", "c"]}}',
    ),
    (
        "notes six advice",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x",'
        ' "progress": {"advice": ["a", "b", "c", "d", "e", "f"]}}',
    ),
    (
        "notes advice null",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x", "progress": {"advice": null}}',
    ),
    (
        "notes a goal closed as open",
        "NotesAnswer",
        '{"title": "T", "summary": "", "topic": "x",'
        ' "progress": {"close_goals": [{"id": "g1", "status": "open"}]}}',
    ),
    ("notes everything missing", "NotesAnswer", "{}"),
    (
        "notes everything wrong",
        "NotesAnswer",
        '{"title": 1, "summary": 2, "topic": 3, "mistakes": 4,'
        ' "vocabulary": 5, "progress": 6, "verdicts": 7, "requests": 8}',
    ),
    *(
        (
            f"check correct {value}",
            "CheckAnswer",
            '{"verdicts": [{"item": "a", "correct": ' + value + "}]}",
        )
        for value in [
            '"true"',
            '"yes"',
            '"on"',
            '"1"',
            '"FALSE"',
            '"n"',
            "1",
            "0",
            "1.0",
            "2",
            "0.5",
            '"maybe"',
            "null",
            '""',
            "[]",
        ]
    ),
    ("check null verdicts", "CheckAnswer", '{"verdicts": null}'),
    ("check verdicts a string", "CheckAnswer", '{"verdicts": "a"}'),
    (
        "check explanation null",
        "CheckAnswer",
        '{"verdicts": [{"item": "a", "correct": true, "explanation": null}]}',
    ),
    (
        "plan",
        "MaterialPlan",
        '{"kind": "guide", "title": "Job interviews", "category": "work", "outline": ["a"]}',
    ),
    ("plan kind poem", "MaterialPlan", '{"kind": "poem", "title": "T"}'),
    ("plan title empty", "MaterialPlan", '{"kind": "exercises", "title": ""}'),
    ("plan title of spaces", "MaterialPlan", '{"kind": "exercises", "title": "  "}'),
    ("plan outline null", "MaterialPlan", '{"kind": "exercises", "title": "T", "outline": null}'),
    (
        "plan outline of thirteen",
        "MaterialPlan",
        json.dumps({"kind": "exercises", "title": "T", "outline": [str(i) for i in range(13)]}),
    ),
    ("plan key null", "MaterialPlan", '{"kind": "exercises", "title": "T", "key": null}'),
    # extra keys
    ("forbid an extra key", "_Forbid", '{"id": "a", "b": 1, "c": 2}'),
    ("forbid an extra key with a line break", "_Forbid", '{"id": "a", "b\\nc": 1}'),
    ("forbid a long extra key", "_Forbid", '{"id": "a", "' + "k" * 400 + '": 1}'),
    (
        "forbid a long extra key past ascii",
        "_Forbid",
        '{"id": "a", "' + "é\\u001c\\u00a0\\u3000" * 120 + '": 1}',
    ),
    ("forbid an extra key before a bad field", "_Forbid", '{"x": 1, "id": 2}'),
    ("allow extra keys", "_Allow", '{"id": "a", "b": [1], "c": {"d": null}}'),
    ("allow a missing id", "_Allow", '{"b": 1}'),
]

# One text for each message `json.loads` raises.
JSON_ERRORS: list[tuple[str, str]] = [
    ("expecting value", '{"a": }'),
    ("expecting value for nan", '{"a": nan}'),
    ("expecting value for a lone minus", '{"a": -}'),
    ("expecting property name", "{'a': 1}"),
    ("expecting property name after a comma", '{"a": 1, 2: 3}'),
    ("expecting a colon", '{"a" 1}'),
    ("expecting a comma", '{"a": 1 "b": 2}'),
    ("expecting a comma in an array", '{"a": [1 2]}'),
    ("trailing comma in an object", '{"a": 1,}'),
    ("trailing comma in an array", '{"a": [1,]}'),
    ("unterminated string", '{"a": "x}'),
    ("invalid control character", '{"a": "x\ty"}'),
    ("invalid escape", '{"a": "\\q"}'),
    ("invalid unicode escape", '{"a": "\\u12"}'),
    ("extra data", '{"a": 1}}'),
    ("an exponent without digits", '{"a": 1e}'),
    ("a lone comma", "{,}"),
]

# ---------------------------------------------------------------- the front matter corpus

WIDE = "name: n\nflag: true\nwhen: 2026-12-01\n"

YAML: list[tuple[str, str, str]] = [
    ("plain", "_Wide", WIDE),
    ("a date from yaml", "_Wide", WIDE),
    ("a naive midnight for a date", "_Wide", WIDE.replace("2026-12-01", "2026-12-01 00:00:00")),
    (
        "an aware midnight for a date",
        "_Wide",
        WIDE.replace("2026-12-01", "2026-12-01T00:00:00+02:00"),
    ),
    ("a time for a date", "_Wide", WIDE.replace("2026-12-01", "2026-12-01T10:00:00Z")),
    ("a quoted date", "_Wide", WIDE.replace("2026-12-01", "'2026-12-01'")),
    ("a timestamp for a date", "_Wide", WIDE.replace("2026-12-01", "1764547200")),
    ("an int for a date", "_Wide", WIDE.replace("2026-12-01", "20261201")),
    ("a float for a date", "_Wide", WIDE.replace("2026-12-01", "1764547200.0")),
    ("a bad date", "_Wide", WIDE.replace("2026-12-01", "'2026-02-30'")),
    ("a date for a datetime", "_Wide", WIDE + "at: 2026-12-01\n"),
    ("an aware datetime", "_Wide", WIDE + "at: 2026-12-01T10:00:00+02:00\n"),
    ("a naive datetime", "_Wide", WIDE + "at: 2026-12-01 10:00:00.5\n"),
    ("a datetime as text", "_Wide", WIDE + "at: '2026-12-01T10:00:00Z'\n"),
    ("a datetime as text with a space", "_Wide", WIDE + "at: '2026-12-01 10:00'\n"),
    ("a timestamp for a datetime", "_Wide", WIDE + "at: 1764547200\n"),
    ("a float timestamp for a datetime", "_Wide", WIDE + "at: 1764547200.25\n"),
    ("a bad datetime", "_Wide", WIDE + "at: 'x'\n"),
    ("a datetime past midnight", "_Wide", WIDE + "at: '2026-12-01T25:00:00'\n"),
    ("bytes for a name", "_Wide", WIDE.replace("name: n", "name: !!binary aGk=")),
    ("bytes not utf-8 for a name", "_Wide", WIDE.replace("name: n", "name: !!binary /w==")),
    ("an int for a name", "_Wide", WIDE.replace("name: n", "name: 12")),
    ("a list for a name", "_Wide", WIDE.replace("name: n", "name: [a]")),
    ("a name of spaces", "_Wide", WIDE.replace("name: n", "name: '   '")),
    ("a long name", "_Wide", WIDE.replace("name: n", "name: abcdefghijk")),
    ("a long name stripped", "_Wide", WIDE.replace("name: n", "name: ' abcdefghij '")),
    ("yaml yes for a flag", "_Wide", WIDE.replace("flag: true", "flag: yes")),
    ("text yes for a flag", "_Wide", WIDE.replace("flag: true", "flag: 'yes'")),
    ("text off for a flag", "_Wide", WIDE.replace("flag: true", "flag: 'OFF'")),
    ("an int for a flag", "_Wide", WIDE.replace("flag: true", "flag: 1")),
    ("a date for a flag", "_Wide", WIDE.replace("flag: true", "flag: 2026-12-01")),
    ("null for a flag", "_Wide", WIDE.replace("flag: true", "flag:")),
    ("a hex count", "_Wide", WIDE + "count: 0x10\n"),
    ("a base 60 count", "_Wide", WIDE + "count: 1:30\n"),
    ("a whole float count", "_Wide", WIDE + "count: 3.0\n"),
    ("a fractional count", "_Wide", WIDE + "count: 3.5\n"),
    ("a bool count", "_Wide", WIDE + "count: no\n"),
    ("a text count", "_Wide", WIDE + "count: ' 7 '\n"),
    ("a nan count", "_Wide", WIDE + "count: .nan\n"),
    ("a date count", "_Wide", WIDE + "count: 2026-12-01\n"),
    ("a kind", "_Wide", WIDE + "kind: guide\n"),
    ("a bad kind", "_Wide", WIDE + "kind: poem\n"),
    ("an int kind", "_Wide", WIDE + "kind: 1\n"),
    ("tags", "_Wide", WIDE + "tags: [a, b]\n"),
    ("tags null", "_Wide", WIDE + "tags:\n"),
    ("tags a set", "_Wide", WIDE + "tags: !!set {a}\n"),
    ("tags an omap", "_Wide", WIDE + "tags: !!omap [{a: 1}]\n"),
    ("tags a mapping", "_Wide", WIDE + "tags: {a: 1}\n"),
    ("tags holding themselves", "_Wide", WIDE + "tags: &t [*t]\n"),
    ("tags holding dates and ints", "_Wide", WIDE + "tags: [2026-12-01, 1, x, ~]\n"),
    ("scores", "_Wide", WIDE + "scores: [1, '2', 3.0]\n"),
    ("scores empty", "_Wide", WIDE + "scores: []\n"),
    ("scores too many", "_Wide", WIDE + "scores: [1, 2, 3, 4]\n"),
    ("scores too many and bad", "_Wide", WIDE + "scores: [x, y, z, w, v]\n"),
    ("scores null", "_Wide", WIDE + "scores:\n"),
    (
        "everything wrong",
        "_Wide",
        "name: []\nflag: maybe\ncount: x\nwhen: x\nat: x\nkind: x\ntags: x\nscores: x\nextra: 1\n",
    ),
    ("a list", "_Wide", "- a\n- b\n"),
    ("a scalar", "_Wide", "just text"),
    ("null", "_Wide", ""),
    ("an int key", "_Wide", WIDE + "1: x\n"),
    ("forbid extra keys", "_Forbid", "id: a\nb: 1\n2: c\n"),
    ("forbid bytes for an id", "_Forbid", "id: !!binary aGk=\n"),
    ("allow extra keys", "_Allow", "id: a\nb: 2026-12-01\n"),
    ("allow an int key", "_Allow", "id: a\n2: x\n"),
    ("allow a true key", "_Allow", "id: a\ntrue: x\n"),
    ("allow a null key", "_Allow", "id: a\n~: x\n"),
    ("allow extra keys in their order", "_Allow", "z: 1\nid: a\nb: [x, 2]\n"),
    ("forbid a true key", "_Forbid", "id: a\ntrue: x\n"),
]

# ---------------------------------------------------------------- the audit's corpus

# Front matter values into each field of `_Wide`: sets, ordered maps, a list holding itself,
# bytes, dates and datetimes, ints and floats past `i64`, NaN and infinities, strings of every
# shape an `int`, `bool`, `date` or `datetime` reads. Ints past `i64` into `count` and `scores`
# are left out: Python reads them, the api's fields are `i64` (ruling).
_VALUES = [
    "!!set {a}",
    "!!set {1, 2}",
    "!!omap [{a: 1}]",
    "!!pairs [{a: b}]",
    "&r [*r]",
    "!!binary aGk=",
    "!!binary /w==",
    "!!binary MjAyNi0xMi0wMQ==",
    "!!binary MTI=",
    "!!binary dHJ1ZQ==",
    "!!binary ZXhlcmNpc2Vz",
    "2026-12-01",
    "2026-12-01 00:00:00",
    "2026-12-01 10:00:00",
    "2026-12-01T00:00:00Z",
    "2026-12-01T10:00:00+05:30",
    str(2**70),
    str(-(2**70)),
    "9223372036854775807",
    "9223372036854775808",
    "-9223372036854775808",
    "-5",
    "0",
    "1",
    "2",
    ".nan",
    ".inf",
    "-.inf",
    "1.0e+20",
    "-1.0e+20",
    "!!float 9.223372036854776e18",
    "!!float 1e30",
    "1e400",
    "-0.0",
    "0.5",
    "1.0",
    "-1.5",
    "-86400.0",
    "true",
    "false",
    "~",
    "1764547200",
    "1764547200000",
    "20000000000",
    "!!float 1764547200.5",
    "!!float 1764547200000.0",
    "{a: 1}",
    "[]",
    "[x]",
    "[x, y, z, w]",
    "''",
    "'yes'",
    "' true'",
    "'TRUE'",
    "'tRuE'",
    "'1_000'",
    "' 1_0 '",
    "'1__0'",
    "' 12 '",
    "'" + chr(0xA0) + "12" + chr(0x3000) + "'",
    "'0x10'",
    "'1e3'",
    "'1.000'",
    "'1.'",
    "'1." + "0" * 10 + "'",
    "'0" * 1 + "0" * 4300 + "1'",
    "'+1'",
    "'-0'",
    "'01'",
    "'-1'",
    "'٣'",
    "'nan'",
    "'inf'",
    "'2026-12-01'",
    "'2026-02-30'",
    "'1764547200'",
    "'1764547200.5'",
    "'1764547200000'",
    "'2026-12-01T10:00'",
    "'2026-12-01T10:00:00.1234567'",
    "'2026-12-01t10:00:00z'",
    "'2026-12-01T10:00:00+0530'",
    "'2026-12-01T10:00:00-23:59'",
    "'2026-12-01 10:00:00.000001'",
    "'exercises'",
    "'Exercises'",
]
_PAST_I64 = {str(2**70), str(-(2**70)), "9223372036854775808"}
_WIDE = "name: n\nflag: true\nwhen: 2026-12-01\n"
_KEYS = [
    "1.5",
    ".nan",
    ".inf",
    "2026-12-01",
    "2026-12-01 10:00:00",
    "2026-12-01T10:00:00Z",
    "-1",
    "-0",
    "0",
    "1",
    "2",
    "true",
    "false",
    "~",
    "!!binary aGk=",
    str(2**70),
    "'1'",
    "0x10",
]
AUDIT_YAML: list[tuple[str, str, str]] = (
    [
        (f"{field} = {value[:40]}", "_Wide", _WIDE + f"{field}: {value}\n")
        for field in ("name", "flag", "count", "when", "at", "kind", "tags", "scores")
        for value in _VALUES
        if not (field == "count" and value in _PAST_I64)
    ]
    + [
        (f"{field} item = {value[:40]}", "_Wide", _WIDE + f"{field}: [{value}]\n")
        for field in ("tags", "scores")
        for value in _VALUES
        if not value.startswith("&") and not (field == "scores" and value in _PAST_I64)
    ]
    + [
        (f"key {key} for {model}", model, f"id: a\n{key}: x\n")
        for key in _KEYS
        for model in ("_Forbid", "_Allow")
    ]
    + [
        (f"the model as {value}", "_Wide", value)
        for value in ["!!set {a}", "!!omap [{a: 1}]", "&r [*r]", "!!binary aGk=", "2026-12-01"]
    ]
    + [
        (
            "errors in order",
            "_Wide",
            "scores: [x, 1, y]\ntags: [1, a, 2]\nname: 5\nflag: maybe\nwhen: x\n",
        ),
        ("keys in order", "_Forbid", "z: 1\nid: 5\n3: x\ny: 2\nn: q\n"),
    ]
)

_AUDIT_RNG = random.Random(7)  # noqa: S311 (a fixed corpus, not a secret)
_JSON_FRAGMENTS = [
    "{",
    "}",
    "[",
    "]",
    ",",
    ":",
    '"a"',
    '"',
    "1",
    "-",
    ".",
    "e",
    "E",
    "+",
    "0",
    "true",
    "nul",
    "NaN",
    "Infinity",
    "\\",
    "\\u",
    "z",
    " ",
    "\n",
    "\t",
    "\x0c",
    "\x00",
    chr(0xFEFF),
    chr(0xA0),
    "'",
    '"version"',
    '"x\\u00e9"',
    '"\\ud800"',
    "1e5",
    "-Infinity",
    '"\\/"',
]
_JSON_FUZZ = sorted(
    {
        "".join(_AUDIT_RNG.choice(_JSON_FRAGMENTS) for _ in range(_AUDIT_RNG.randint(1, 8)))
        for _ in range(400)
    }
)
_DUMP_CHARS = [
    chr(code)
    for code in [
        *range(0x30),
        0x5C,
        0x7F,
        0x80,
        0x85,
        0xA0,
        0xAD,
        0x2028,
        0x2029,
        0xFEFF,
        0xFFFD,
        0x1F600,
        0x10FFFF,
        0xE9,
        0x301,
    ]
]


def _hostile(index: int) -> str:
    text = "".join(_AUDIT_RNG.choice(_DUMP_CHARS) for _ in range(_AUDIT_RNG.randint(0, 12)))
    return json.dumps(
        {
            "agent_focus": text,
            "agent_advice": [text, text[::-1]],
            "failed": [{"id": str(index), "text": text, "error": text}],
        }
    )


def _created_on_value(value: str) -> str:
    return '{"created": [{"path": "a", "kind": "guide", "key": "a", "created": ' + value + "}]}"


def _set_text(value: str) -> str:
    return (
        '{"items": [{"id": "a", "path": "a", "set": '
        + value
        + ', "number": 1, "prompt": "p", "answers": []}]}'
    )


# `state.json`: random JSON (every `json.loads` message), strings `dump_state` must escape as
# `json.dumps` does, a version a hair under 1, dates from NaN, infinities and timestamps, and
# int strings at pydantic's limits.
AUDIT_STATE: list[tuple[str, str, bool]] = (
    [(f"json {index} {text[:20]!r}", text, False) for index, text in enumerate(_JSON_FUZZ)]
    + [(f"dump {index}", _hostile(index), False) for index in range(60)]
    + [
        ("version 0.9999999999999999", '{"version": 0.9999999999999999}', False),
        ("version 1.0000000000000002", '{"version": 1.0000000000000002}', False),
        ("version 1e0", '{"version": 1e0}', False),
        ("version 1.00000000000000001", '{"version": 1.00000000000000001}', False),
        ("version -1", '{"version": -1}', False),
        ("created NaN", _created_on_value("NaN"), False),
        ("created Infinity", _created_on_value("Infinity"), False),
        ("created -Infinity", _created_on_value("-Infinity"), False),
        ("created 1e30", _created_on_value("1e30"), False),
        ("created in milliseconds", _created_on_value("1764547200000"), False),
        ("created -86400.0", _created_on_value("-86400.0"), False),
        ("created past i64", _created_on_value("99999999999999999999"), False),
        ("set of zeros then 1", _set_text('"' + "0" * 4301 + '1"'), False),
        ("set 1. then zeros", _set_text('"1.' + "0" * 5000 + '"'), False),
        ("set 1.", _set_text('"1."'), False),
        ("set 1e20", _set_text("1e20"), False),
    ]
)

_CUT_PARTS = [
    chr(code) for code in (0x6B, 0xE9, 0x1F600, 0x20, 0x1C, 0xA0, 0x2028, 0x3000, 0x09, 0x0A, 0x301)
]
_SPACES = [
    chr(code)
    for code in (
        0x20,
        0x09,
        0x0B,
        0x0C,
        0x0D,
        0x1C,
        0x1D,
        0x1E,
        0x1F,
        0x85,
        0xA0,
        0x1680,
        0x2000,
        0x200A,
        0x2028,
        0x2029,
        0x202F,
        0x205F,
        0x3000,
        0x200B,
        0x180E,
        0xFEFF,
    )
]
# Answers: `_one_line`'s cut through every kind of white space and astral characters, the
# fence's white space, and the order of problems in nested models.
AUDIT_ANSWERS: list[tuple[str, str, str]] = (
    [
        (
            f"cut {index}",
            "_Forbid",
            json.dumps(
                {
                    "id": "a",
                    "".join(
                        _AUDIT_RNG.choice(_CUT_PARTS) for _ in range(_AUDIT_RNG.randint(250, 320))
                    ): 1,
                }
            ),
        )
        for index in range(20)
    ]
    + [
        (
            f"fence then U+{ord(space):04X}",
            "_Answer",
            "```json" + space + '\n{"title": "T", "count": 1}\n```',
        )
        for space in _SPACES
    ]
    + [
        (
            f"a key holding U+{ord(space):04X}",
            "_Forbid",
            json.dumps({"id": "a", "x" + space + "y": 1}),
        )
        for space in _SPACES
    ]
    + [
        (
            "nested problems in order",
            "NotesAnswer",
            json.dumps(
                {
                    "title": "T",
                    "summary": "",
                    "topic": "x",
                    "verdicts": [{"item": "a", "correct": "x"}, {"item": 1}],
                    "mistakes": [{"key": 1, "label": 2}],
                    "progress": {"close_goals": [{"id": 1}], "advice": [1]},
                }
            ),
        ),
        (
            "item problems before a field's",
            "_Answer",
            json.dumps({"items": [{"answer": 1}, 5, {}], "count": "x"}),
        ),
        (
            "a null list holding problems",
            "NotesAnswer",
            json.dumps({"title": "T", "summary": "", "topic": "x", "requests": [1, None, "a"]}),
        ),
    ]
)


# ---------------------------------------------------------------- recording


def _value(value: Any) -> Any:
    if isinstance(value, datetime):
        return {"datetime": value.isoformat()}
    if isinstance(value, date):
        return {"date": value.isoformat()}
    if isinstance(value, dict):
        return {str(key): _value(inner) for key, inner in value.items()}
    if isinstance(value, list | tuple):
        return [_value(inner) for inner in value]
    return value


def _issue(error: Any) -> list[object]:
    return [list(error["loc"]), error["type"], error["msg"]]


def record_state(name: str, text: str, rust_refuses: bool) -> dict[str, object]:
    case: dict[str, object] = {"name": name, "text": text, "rust_refuses": rust_refuses}
    try:
        state = parse_state(text)
    except StateError as error:
        case["error"] = str(error)
        try:
            NotebookState.model_validate(json.loads(text))
        except ValidationError as invalid:
            case["first"] = _issue(invalid.errors(include_url=False)[0])
            case["count"] = invalid.error_count()
        except Exception:  # noqa: S110 (a decode error, or not an object: no validation)
            pass
        return case
    except (ValueError, RecursionError) as error:
        case["escaped"] = type(error).__name__
        return case
    case["dump"] = dump_state(state)
    return case


def record_answer(name: str, model: str, raw: str) -> dict[str, object]:
    case: dict[str, object] = {"name": name, "model": model, "raw": raw}
    try:
        answer = parse_json_answer(raw, MODELS[model])
    except AnswerParseError as error:
        case["error"] = str(error)
        return case
    case["value"] = _value(answer.model_dump())
    return case


def record_json_error(name: str, text: str) -> dict[str, object]:
    try:
        json.loads(text)
    except json.JSONDecodeError as error:
        msg = error.msg
    else:
        raise AssertionError(name)
    state = record_state(name, text, False)
    answer = record_answer(name, "_Answer", text)
    return {
        "name": name,
        "text": text,
        "msg": msg,
        "state": state["error"],
        "answer": answer["error"],
    }


def record_yaml(name: str, model: str, text: str) -> dict[str, object]:
    case: dict[str, object] = {"name": name, "model": model, "text": text}
    loaded = _safe_load(text)
    try:
        value = MODELS[model].model_validate(loaded)
    except ValidationError as error:
        case["errors"] = [_issue(issue) for issue in error.errors(include_url=False)]
        return case
    case["value"] = _value(value.model_dump())
    return case


def _dump(golden: dict[str, Any]) -> str:
    """The golden, one case per line."""

    def block(items: list[Any]) -> str:
        lines = ",\n".join(json.dumps(item, separators=(",", ":")) for item in items)
        return "[\n" + lines + "\n]"

    parts = [f'"versions": {json.dumps(golden["versions"])}']
    parts += [f"{json.dumps(name)}: {block(golden[name])}" for name in list(golden)[1:]]
    return "{\n" + ",\n".join(parts) + "\n}\n"


# Texts too large for the golden, which the Rust test builds: Python's answers are checked here.
DEEP_STATE = '{"created": ' + "[" * 100_000 + "]" * 100_000 + "}"
DEEP_ANSWER = '{"title": "T", "count": 1, "items": ' + "[" * 500_000 + "]" * 500_000 + "}"
TOO_LARGE = "The JSON is too large or too deeply nested to read."


def check_deep() -> None:
    """`parse_state` lets `RecursionError` out of 100,000 levels (a 500 in Python; a
    `StateError` in Rust, ruling), and `parse_json_answer` says the answer is too deep."""
    try:
        parse_state(DEEP_STATE)
    except RecursionError:
        pass
    else:
        raise AssertionError("100,000 levels of state.json read")
    said = ""
    try:
        parse_json_answer(DEEP_ANSWER, _Answer)
    except AnswerParseError as error:
        said = str(error)
    assert said == TOO_LARGE, said


def main() -> None:
    assert pydantic.VERSION == "2.14.1", pydantic.VERSION
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    sys.setrecursionlimit(1000)
    check_deep()
    golden: dict[str, Any] = {
        "versions": {
            "pydantic": pydantic.VERSION,
            "python": ".".join(str(part) for part in sys.version_info[:3]),
        },
        "state": [record_state(*case) for case in STATE],
        "answers": [record_answer(*case) for case in ANSWERS + AUDIT_ANSWERS],
        "json_errors": [record_json_error(*case) for case in JSON_ERRORS],
        "yaml": [record_yaml(*case) for case in YAML],
        "audit_state": [record_state(*case) for case in AUDIT_STATE],
        "audit_yaml": [record_yaml(*case) for case in AUDIT_YAML],
    }
    for section in ("state", "answers", "json_errors", "yaml", "audit_state", "audit_yaml"):
        names = [case["name"] for case in golden[section]]
        assert len(names) == len(set(names)), section
    dumped = _dump(golden)
    assert json.loads(dumped) == golden
    size = len(dumped.encode("utf-8"))
    assert size < 1000 * 1024, f"lax.json would be {size} bytes"
    OUTPUT.write_text(dumped, encoding="utf-8")


if __name__ == "__main__":
    main()
