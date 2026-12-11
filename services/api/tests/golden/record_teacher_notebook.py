"""Record `teacher_notebook.json`: the note-taker's prompts, messages and answers, and the exercise
files, as the Python api makes them (`vt_api.teacher.{prompts,notebook}`,
`vt_api.domain.notebook.exercises`, the worker's `_SET_HEADING`), for
`services/api/tests/teacher_notebook.rs` and `services/api/tests/notebook_exercises.rs`.

Run from the repository root with the repository's virtual environment, then commit both files:

    .venv/bin/python -I services/api/tests/golden/record_teacher_notebook.py

The sections:
- `versions`: Python's, pydantic's and PyYAML's.
- `prompts`: each prompt's text (`Template.template`, or the string for `JSON_ONLY`).
- `progress_texts`: `progress.md` texts by name, which the message cases name. Each is read by
  `read_progress`; the Rust tests read it with Task 8's `read_progress`.
- `notes`, `check`, `plan`, `exercises`, `guide`, `retry`: a builder's arguments and its
  messages as `[role, content]`, or for `notes` what `_progress` raised (`raised`: the class and
  `str()`), where pydantic's JSON dump or `safe_dump` failed.
- `answers`: per model, JSON inputs (as text) and `model_validate`'s outcome: `value`, the
  `model_dump(mode="json")`, or `errors`, every problem's `[loc, type, msg]` in pydantic's order.
- `append_set`, `filled_items`, `write_verdicts`, `answer_matches`: the exercise file functions
  over hand-edited files. A set is given as the JSON the model answered; records as
  `ExerciseItemRecord.model_dump(mode="json")`.
- `set_headings`: the worker's `_SET_HEADING.findall(text)`, as the matched digits.
"""

import importlib.metadata
import json
import sys
from datetime import date
from pathlib import Path
from string import Template
from typing import Any

import pydantic
import yaml
from pydantic import BaseModel, ValidationError

from vt_api.domain.llm import ChatMessage
from vt_api.domain.notebook.exercises import (
    ExerciseSet,
    FilledItem,
    Verdict,
    answer_matches,
    append_set,
    filled_items,
    write_verdicts,
)
from vt_api.domain.notebook.frontmatter import join_front_matter
from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import read_progress
from vt_api.domain.notebook.state import ExerciseItemRecord
from vt_api.services.notebook_worker import _SET_HEADING
from vt_api.teacher import prompts
from vt_api.teacher.notebook import (
    CheckAnswer,
    MaterialPlan,
    MistakeAnswer,
    NotesAnswer,
    VerdictAnswer,
    VocabularyAnswer,
    check_messages,
    exercises_messages,
    guide_messages,
    notes_messages,
    plan_messages,
    retry_messages,
)
from vt_contracts.learner import LearnerProfile

OUTPUT = Path(__file__).with_name("teacher_notebook.json")
MAX_BYTES = 1000 * 1024

TRICKY = "it costs $5, ${level} or $$ {0} {title} $"
TODAY = [2026, 12, 1]
KEY = "past-simple-irregular"
PATH = "exercises/past-simple-irregular.md"

PROMPT_NAMES = [
    "JSON_ONLY",
    "NOTES",
    "NOTES_CONTEXT",
    "CHECK",
    "CHECK_CONTEXT",
    "MATERIAL_PLAN",
    "MATERIAL_CONTEXT",
    "EXERCISES",
    "EXERCISES_CONTEXT",
    "GUIDE",
    "GUIDE_CONTEXT",
    "RETRY",
]

# ---------------------------------------------------------------- progress files

GOAL = {"id": "g1", "title": "Hold a job interview in English", "since": "2026-11-20"}

PROGRESS_TEXTS: dict[str, str] = {
    "progress": join_front_matter(
        {
            "type": "progress",
            "goals": [GOAL],
            "focus": "Irregular past forms",
            "advice": ["Say the past form aloud before the sentence."],
        },
        "",
    ),
    "closed goal": join_front_matter(
        {
            "goals": [
                GOAL,
                {"id": "g2", "title": "Order food", "status": "done", "since": "2026-11-01"},
            ],
            "focus": "Irregular past forms",
            "advice": ["Say the past form aloud before the sentence."],
        },
        "",
    ),
    "tricky": join_front_matter(
        {
            "goals": [{"id": "g1", "title": TRICKY}],
            "focus": TRICKY,
            "advice": [TRICKY],
            "note": TRICKY,
        },
        "",
    ),
    "empty": "",
    "only a type": "---\ntype: progress\n---\n",
    "goals as strings and an empty advice": (
        "---\ngoals:\n- Talk about my job\n- id: g7\n  title: Read a novel\n  status: dropped\n"
        "advice:\nfocus: ''\nupdated: 2026-12-01T10:00:00Z\n---\n"
    ),
    "learner's own keys of every type": (
        "---\ngoals: []\nfocus: Listening\nwhen: 2026-12-01\nat: 2026-12-01 10:00:00+01:00\n"
        "count: 3\nratio: 1.5\nbig: 123456789012345678901234567890\nflag: yes\nnothing: ~\n"
        "nested: {a: 1, b: [x, ~, 2026-12-01], c: {d: null}}\ntags: [a, b]\n"
        "text: 'it''s: \"quoted\" # not a comment'\nlong: "
        + "word "
        * 60
        + "\nmultiline: |\n  line one\n  line two\n"
        "unicode: \xbfQu\xe9 tal? \U0001f600\n---\n"
    ),
    "goal extras": (
        "---\ngoals:\n- id: g1\n  title: Speak\n  since: 2026-11-20\n  why: For work\n"
        "  priority: 2\n  due: 2027-01-01\n---\n"
    ),
    "a set and pairs": "---\ntags: !!set {a}\npairs: !!omap [{x: 1}, {y: 2}]\n---\n",
    "utf-8 bytes": "---\nblob: !!binary aGk=\n---\n",
    "bytes that are not utf-8": "---\nblob: !!binary /w==\n---\n",
    "floats": "---\ninf: .inf\nnan: .nan\nneg: -.inf\nzero: -0.0\n---\n",
    "a key that is not a string": "---\n1: one\ntrue: yes\n2026-12-01: day\n---\n",
    "a value holding itself": "---\nloop: &a [*a]\n---\n",
}


def _nested(levels: int, leaf: str) -> str:
    return "[" * levels + leaf + "]" * levels


# pydantic's JSON dump of an extra counts every value on the way down, the extra itself first and
# the last scalar too (a mapping's keys not): the 256th raises "Circular reference detected
# (depth exceeded)". `CSafeLoader` reads nesting to 1000.
DEEP_TEXTS: dict[str, str] = {
    "255 lists, the last empty": f"---\ndeep: {_nested(254, '[]')}\n---\n",
    "256 lists, the last empty": f"---\ndeep: {_nested(255, '[]')}\n---\n",
    "a text 255 deep": f"---\ndeep: {_nested(254, 'a')}\n---\n",
    "a text 256 deep": f"---\ndeep: {_nested(255, 'a')}\n---\n",
    "a null 256 deep": f"---\ndeep: {_nested(255, 'null')}\n---\n",
    "a nan 256 deep": f"---\ndeep: {_nested(255, '.nan')}\n---\n",
    "a mapping's value 255 deep": "---\ndeep: " + "{k: " * 254 + "1" + "}" * 254 + "\n---\n",
    "a mapping's value 256 deep": "---\ndeep: " + "{k: " * 255 + "1" + "}" * 255 + "\n---\n",
    "an empty mapping 256 deep": f"---\ndeep: {_nested(255, '{}')}\n---\n",
    "a set's member 255 deep": f"---\ndeep: {_nested(253, '!!set {a}')}\n---\n",
    "a set's member 256 deep": f"---\ndeep: {_nested(254, '!!set {a}')}\n---\n",
    "a pair's key 255 deep": f"---\ndeep: {_nested(252, '!!pairs [a: b]')}\n---\n",
    "a pair's key 256 deep": f"---\ndeep: {_nested(253, '!!pairs [a: b]')}\n---\n",
    "a goal's extra 255 deep": f"---\ngoals:\n- title: Speak\n  deep: {_nested(254, 'a')}\n---\n",
    "a goal's extra 256 deep": f"---\ngoals:\n- title: Speak\n  deep: {_nested(255, 'a')}\n---\n",
    "an alias 256 deep": f"---\nleaf: &l [[a]]\ndeep: {_nested(253, '*l')}\n---\n",
    "a null extra and a text 256 deep": f"---\nx: null\ndeep: {_nested(255, 'a')}\n---\n",
    "a text 300 deep": f"---\ndeep: {_nested(299, 'a')}\n---\n",
}
PROGRESS_TEXTS |= DEEP_TEXTS

# ---------------------------------------------------------------- message cases


def _profile(level: str, explanations: str) -> dict[str, str]:
    return {"level": level, "explanations": explanations}


B1_NATIVE = _profile("B1", "native")
C1_ENGLISH = _profile("C1", "english")

KNOWN_KEYS = [
    [KEY, "Irregular past simple", 4, ["I goed \u2192 I went"]],
    ["articles", "Articles", 1, []],
]
MANY_KEYS = [[f"key-{n:02}", f"Label {n}", 50 - n, []] for n in range(45)]

RECORD = {
    "id": "past-simple-irregular/1/2",
    "path": PATH,
    "set": 1,
    "number": 2,
    "prompt": "Last summer we ____ (go) to the beach.",
    "answers": ["went"],
    "verdict": None,
}
RECORD_2 = {
    "id": "past-simple-irregular/1/3",
    "path": PATH,
    "set": 1,
    "number": 3,
    "prompt": "She ____ (buy) a new phone last week.",
    "answers": ["bought", "has bought"],
    "verdict": None,
}
TRICKY_RECORD = RECORD | {"prompt": f"{TRICKY} ____", "answers": [TRICKY]}

TRANSCRIPT = (
    "**You:** Yesterday I goed to a job interview.\n\n"
    "**Tutor:** That sounds exciting! How did it go?"
)

NOTES_CASES: list[dict[str, Any]] = [
    {"name": "the test's", "progress": "progress", "to_check": [[RECORD, "gone"]]},
    {"name": "nothing known", "known_keys": [], "progress": None, "to_check": []},
    {"name": "english explanations", "profile": C1_ENGLISH, "progress": None},
    {"name": "a1 learner", "profile": _profile("A1", "native"), "native_language": "pt-BR"},
    {"name": "no native language", "native_language": "", "progress": None},
    {"name": "45 keys, 40 shown", "known_keys": MANY_KEYS, "progress": None},
    {"name": "a closed goal", "progress": "closed goal"},
    {"name": "two items", "to_check": [[RECORD, "gone"], [RECORD_2, "buyed"]]},
    {
        "name": "dollars and braces everywhere",
        "transcript": TRICKY,
        "known_keys": [["dollar-sign", TRICKY, 1, []]],
        "progress": "tricky",
        "to_check": [[TRICKY_RECORD, TRICKY]],
    },
    {"name": "an empty progress file", "progress": "empty"},
    {"name": "a progress file with only a type", "progress": "only a type"},
    {"name": "goals as strings", "progress": "goals as strings and an empty advice"},
    {"name": "the learner's own keys", "progress": "learner's own keys of every type"},
    {"name": "goal extras", "progress": "goal extras"},
    {"name": "a set and pairs", "progress": "a set and pairs"},
    {"name": "utf-8 bytes", "progress": "utf-8 bytes"},
    {"name": "bytes that are not utf-8", "progress": "bytes that are not utf-8"},
    {"name": "floats", "progress": "floats"},
    {"name": "keys that are not strings", "progress": "a key that is not a string"},
    {"name": "a value holding itself", "progress": "a value holding itself"},
    *({"name": name, "progress": name} for name in DEEP_TEXTS),
    {"name": "another day", "today": [2027, 1, 31], "transcript": "**You:** Hi\n"},
    {"name": "an empty transcript", "transcript": "", "progress": None, "to_check": []},
    {
        "name": "items with pipes and line breaks",
        "to_check": [[RECORD | {"answers": ["a | b", "c"]}, "x\ny | z"]],
    },
]


def _key_counts(rows: list[list[Any]]) -> list[KeyCount]:
    return [
        KeyCount(key, label, sessions, tuple(examples)) for key, label, sessions, examples in rows
    ]


def _filled(rows: list[list[Any]]) -> list[FilledItem]:
    return [
        FilledItem(record=ExerciseItemRecord.model_validate(record), answer=answer)
        for record, answer in rows
    ]


def _messages(messages: list[ChatMessage]) -> list[list[str]]:
    return [[message.role, message.content] for message in messages]


def record_notes() -> list[dict[str, Any]]:
    recorded = []
    for case in NOTES_CASES:
        context = {
            "transcript": case.get("transcript", TRANSCRIPT),
            "profile": case.get("profile", B1_NATIVE),
            "native_language": case.get("native_language", "es"),
            "known_keys": case.get("known_keys", KNOWN_KEYS),
            "progress": case.get("progress", "progress"),
            "to_check": case.get("to_check", [[RECORD, "gone"]]),
            "today": case.get("today", TODAY),
        }
        name = context["progress"]
        progress = None if name is None else read_progress(PROGRESS_TEXTS[name])
        entry: dict[str, Any] = {"name": case["name"], **context, "messages": None, "raised": None}
        try:
            entry["messages"] = _messages(
                notes_messages(
                    transcript=context["transcript"],
                    profile=LearnerProfile.model_validate(context["profile"]),
                    native_language=context["native_language"],
                    known_keys=_key_counts(context["known_keys"]),
                    progress=progress,
                    to_check=_filled(context["to_check"]),
                    today=date(*context["today"]),
                )
            )
        except Exception as error:  # the dump: pydantic's, or `safe_dump`'s
            entry["raised"] = {"class": type(error).__name__, "str": str(error)}
        recorded.append(entry)
    return recorded


def record_check() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        {
            "profile": B1_NATIVE,
            "native_language": "es",
            "to_check": [[RECORD, "gone"], [RECORD_2, "buyed"]],
        },
        {"profile": C1_ENGLISH, "native_language": "es", "to_check": [[RECORD_2, "buyed"]]},
        {"profile": B1_NATIVE, "native_language": "es", "to_check": []},
        {"profile": B1_NATIVE, "native_language": "fr", "to_check": [[TRICKY_RECORD, TRICKY]]},
    ]
    return [
        case
        | {
            "messages": _messages(
                check_messages(
                    profile=LearnerProfile.model_validate(case["profile"]),
                    native_language=case["native_language"],
                    to_check=_filled(case["to_check"]),
                )
            )
        }
        for case in cases
    ]


def record_plan() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        {
            "request": "Exercises on irregular verbs, please",
            "profile": B1_NATIVE,
            "native_language": "es",
            "known_keys": KNOWN_KEYS,
            "avoid": ["exercises/articles.md", "guides/grammar/phrasal-verbs.md"],
        },
        {
            "request": "A guide to phrasal verbs",
            "profile": C1_ENGLISH,
            "native_language": "es",
            "known_keys": [],
            "avoid": [],
        },
        {
            "request": TRICKY,
            "profile": B1_NATIVE,
            "native_language": "es",
            "known_keys": [["dollar-sign", TRICKY, 1, []]],
            "avoid": [TRICKY],
        },
        {
            "request": "",
            "profile": B1_NATIVE,
            "native_language": "es",
            "known_keys": MANY_KEYS,
            "avoid": ["a", "b"],
        },
    ]
    return [
        case
        | {
            "messages": _messages(
                plan_messages(
                    request=case["request"],
                    profile=LearnerProfile.model_validate(case["profile"]),
                    native_language=case["native_language"],
                    known_keys=_key_counts(case["known_keys"]),
                    avoid=case["avoid"],
                )
            )
        }
        for case in cases
    ]


def record_exercises() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        {
            "key": KEY,
            "label": "Irregular past simple",
            "examples": ["I goed \u2192 I went", "she buyed \u2192 she bought"],
            "request": "With work situations",
        },
        {"key": KEY, "label": "", "examples": [], "request": None},
        {"key": "dollar-sign", "label": TRICKY, "examples": [TRICKY], "request": TRICKY},
        {"key": "x", "label": "X", "examples": ["a"], "request": ""},
    ]
    return [
        case
        | {"profile": B1_NATIVE, "native_language": "es"}
        | {
            "messages": _messages(
                exercises_messages(
                    key=case["key"],
                    label=case["label"],
                    examples=case["examples"],
                    profile=LearnerProfile.model_validate(B1_NATIVE),
                    native_language="es",
                    request=case["request"],
                )
            )
        }
        for case in cases
    ]


GUIDE_PLAN = {
    "kind": "guide",
    "title": "Phrases for job interviews",
    "category": "interviews",
    "outline": ["Introducing yourself", "Talking about past jobs", "Asking questions at the end"],
}


def record_guide() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        {"plan": GUIDE_PLAN, "profile": B1_NATIVE, "request": "A guide for my interview next week"},
        {"plan": GUIDE_PLAN | {"outline": []}, "profile": C1_ENGLISH, "request": None},
        {
            "plan": {"kind": "guide", "title": TRICKY, "category": TRICKY, "outline": [TRICKY]},
            "profile": B1_NATIVE,
            "request": TRICKY,
        },
        {
            "plan": {"kind": "exercises", "title": "T", "key": "k"},
            "profile": B1_NATIVE,
            "request": "",
        },
    ]
    return [
        case
        | {"native_language": "es"}
        | {
            "messages": _messages(
                guide_messages(
                    plan=MaterialPlan.model_validate(case["plan"]),
                    profile=LearnerProfile.model_validate(case["profile"]),
                    native_language="es",
                    request=case["request"],
                )
            )
        }
        for case in cases
    ]


def record_retry() -> list[dict[str, Any]]:
    asked = [["system", "Take notes."], ["user", TRANSCRIPT]]
    cases: list[dict[str, Any]] = [
        {
            "asked": asked,
            "raw": '{"title": "", "summary": "S", "topic": "x"}',
            "problem": "title: String should have at least 1 character",
        },
        {"asked": asked, "raw": "not json", "problem": "The answer has no JSON object."},
        {"asked": asked, "raw": "{}", "problem": "The JSON is nested too deeply. "},
        {"asked": asked, "raw": "{}", "problem": "x .. . ."},
        {"asked": [], "raw": TRICKY, "problem": f"{TRICKY} is wrong"},
        {"asked": [], "raw": "", "problem": ""},
        {"asked": [], "raw": "", "problem": "ends in a question?"},
    ]
    return [
        case
        | {
            "messages": _messages(
                retry_messages(
                    [ChatMessage(role, content) for role, content in case["asked"]],
                    case["raw"],
                    case["problem"],
                )
            )
        }
        for case in cases
    ]


# ---------------------------------------------------------------- answers

MISTAKE = {"key": KEY, "label": "Pasado simple irregular"}
WORD = {"term": "r\xe9sum\xe9", "meaning": "curr\xedculum"}
MINIMAL = {"title": "T", "summary": "S", "topic": "x"}
ITEM = {"prompt": "Yesterday I ____ (go) to the office.", "answers": ["went"]}

ANSWER_INPUTS: dict[str, list[object]] = {
    "NotesAnswer": [
        MINIMAL,
        MINIMAL | {"title": "  Spaced  "},
        MINIMAL | {"title": "   "},
        MINIMAL | {"title": ""},
        MINIMAL | {"title": "t" * 120},
        MINIMAL | {"title": "t" * 121},
        MINIMAL | {"title": " " + "t" * 120 + " "},
        MINIMAL | {"summary": "s" * 600},
        MINIMAL | {"summary": "s" * 601},
        MINIMAL | {"summary": "\xe9" * 600},
        MINIMAL | {"mistakes": [MISTAKE] * 10, "vocabulary": [WORD] * 15, "requests": ["r"] * 5},
        MINIMAL | {"mistakes": [MISTAKE] * 11},
        MINIMAL | {"vocabulary": [WORD] * 16},
        MINIMAL | {"requests": ["r"] * 6},
        MINIMAL | {"mistakes": [MISTAKE | {"examples": ["e"] * 6}]},
        MINIMAL | {"mistakes": None, "vocabulary": None, "verdicts": None, "requests": None},
        MINIMAL | {"progress": None},
        MINIMAL | {"progress": {}},
        MINIMAL
        | {
            "progress": {
                "add_goals": ["a", "b"],
                "close_goals": [{"id": "g1", "status": "done"}, {"id": "g2", "status": "dropped"}],
                "focus": "f",
                "advice": ["x"] * 5,
            }
        },
        MINIMAL | {"progress": {"add_goals": ["a", "b", "c"]}},
        MINIMAL | {"progress": {"close_goals": [{"id": "g1", "status": "active"}]}},
        MINIMAL | {"progress": {"advice": ["x"] * 6}},
        MINIMAL | {"progress": {"advice": None, "focus": None, "add_goals": None}},
        MINIMAL
        | {"progress": {"extra": 1, "close_goals": [{"id": "g1", "status": "done", "why": "x"}]}},
        MINIMAL
        | {
            "verdicts": [
                {"item": "a/1/1", "correct": True},
                {"item": "a/1/2", "correct": "false", "explanation": "e"},
            ]
        },
        MINIMAL
        | {
            "verdicts": [
                {"item": "a/1/1", "correct": 1},
                {"item": "a/1/2", "correct": "yes"},
                {"item": "a/1/3", "correct": 2},
            ]
        },
        MINIMAL | {"verdicts": [{"item": 5, "correct": None}]},
        MINIMAL | {"mood": "happy", "mistakes": [MISTAKE | {"severity": 3}]},
        MINIMAL | {"mistakes": [{"key": "k"}], "vocabulary": [{"term": "t"}]},
        MINIMAL | {"title": 5, "summary": None, "topic": ["x"]},
        {"summary": "S"},
        {},
        [],
        "text",
        None,
        MINIMAL | {"requests": [1, "two", None]},
        MINIMAL | {"mistakes": "none"},
        MINIMAL | {"vocabulary": [WORD | {"example": None}]},
    ],
    "CheckAnswer": [
        {},
        {"verdicts": None},
        {"verdicts": []},
        {"verdicts": [{"item": "a/1/1", "correct": True}], "mood": "happy"},
        {"verdicts": [{"item": "a/1/1"}]},
        {"verdicts": "none"},
        [],
    ],
    "MaterialPlan": [
        {"kind": "exercises", "title": "Irregular verbs"},
        {"kind": "guide", "title": "Interview phrases", "category": "interviews", "slug": "x"},
        {"kind": "video", "title": "T"},
        {"kind": "Guide", "title": "T"},
        {"kind": "guide", "title": ""},
        {"kind": "guide", "title": "t" * 120, "outline": ["s"] * 12},
        {"kind": "guide", "title": "t" * 121},
        {"kind": "guide", "title": "T", "outline": ["s"] * 13},
        {"kind": "guide", "title": "  ", "key": None, "category": None},
        {"kind": "exercises", "title": "T", "key": 5},
        {"kind": "guide", "title": "T", "outline": None},
        {"title": "T"},
        {},
    ],
    "MistakeAnswer": [
        MISTAKE,
        MISTAKE | {"examples": None},
        {"key": "k"},
        MISTAKE | {"examples": ["e"] * 5},
    ],
    "VocabularyAnswer": [WORD, WORD | {"example": "x"}, {"term": "t"}, WORD | {"meaning": 5}],
    "VerdictAnswer": [
        {"item": "a/1/1", "correct": True},
        {"item": "a/1/1", "correct": "true"},
        {"item": "a/1/1", "correct": "off"},
        {"item": "a/1/1", "correct": 0.0},
        {"item": "a/1/1", "correct": 1.5},
        {"item": "a/1/1"},
        {"item": "a/1/1", "correct": True, "explanation": None},
    ],
    "ExerciseSet": [
        {"title": "T", "items": [ITEM] * 5},
        {"title": "T", "items": [ITEM] * 10},
        {"title": "T", "items": [ITEM] * 4},
        {"title": "T", "items": [ITEM] * 11},
        {
            "title": "T",
            "items": [ITEM] * 4
            + [{"prompt": "Yesterday I went to the office.", "answers": ["went"]}],
        },
        {
            "title": "T",
            "items": [ITEM] * 4
            + [{"prompt": "Yesterday I ____ to the ____.", "answers": ["went"]}],
        },
        {"title": "T", "items": [ITEM] * 4 + [{"prompt": "I ____ (go).", "answers": []}]},
        {"title": "T", "items": [ITEM] * 4 + [ITEM | {"hint": "go \u2192 went"}]},
        {
            "title": "T",
            "items": [
                {"prompt": "Yesterday I _____ (go) to the office.", "answers": ["went"]},
                {"prompt": "Yesterday I ______ (go).", "answers": ["went"]},
                {"prompt": "A: Where?\nB: I ____ (go) to the office.", "answers": ["went"]},
                {"prompt": "Yesterday I ____ (go)\u2028to the office.", "answers": ["went"]},
                {"prompt": "  spaced   ___   out  ", "answers": ["x"]},
            ],
        },
        {
            "title": "T",
            "items": [ITEM] * 4 + [{"prompt": "two __ __ blanks? no: ___ one", "answers": ["x"]}],
        },
        {"title": "T", "items": [ITEM] * 4 + [{"prompt": "a ________ b ___", "answers": ["x"]}]},
        {"title": "T", "items": [ITEM] * 4 + [{"prompt": "tab\t____\x0bx\x1cy", "answers": ["x"]}]},
        {"title": "T", "items": [ITEM] * 4 + [{"prompt": 5, "answers": ["x"]}]},
        {"title": "T", "items": [ITEM] * 4 + [{"prompt": "a ____", "answers": "x"}]},
        {"items": [ITEM] * 5},
        {"title": "T", "items": None},
        {"title": "T", "items": [ITEM] * 4 + ["x"]},
    ],
}

MODELS: dict[str, type[BaseModel]] = {
    "NotesAnswer": NotesAnswer,
    "CheckAnswer": CheckAnswer,
    "MaterialPlan": MaterialPlan,
    "MistakeAnswer": MistakeAnswer,
    "VocabularyAnswer": VocabularyAnswer,
    "VerdictAnswer": VerdictAnswer,
    "ExerciseSet": ExerciseSet,
}


def record_answers() -> dict[str, list[dict[str, Any]]]:
    recorded: dict[str, list[dict[str, Any]]] = {}
    for name, inputs in ANSWER_INPUTS.items():
        model = MODELS[name]
        cases = []
        for value in inputs:
            case: dict[str, Any] = {"input": json.dumps(value, ensure_ascii=False)}
            try:
                case["value"] = model.model_validate(value).model_dump(mode="json")
                case["errors"] = None
            except ValidationError as error:
                case["value"] = None
                case["errors"] = [
                    [list(problem["loc"]), problem["type"], problem["msg"]]
                    for problem in error.errors(include_url=False, include_input=False)
                ]
            cases.append(case)
        recorded[name] = cases
    return recorded


# ---------------------------------------------------------------- exercise files

ITEMS: list[dict[str, Any]] = [
    {"prompt": "Yesterday I ____ (go) to the office.", "answers": ["went"]},
    {"prompt": "Last summer we ____ (go) to the beach.", "answers": ["went"]},
    {"prompt": "She ____ (buy) a new phone last week.", "answers": ["bought"]},
    {"prompt": "They ____ (see) the film twice.", "answers": ["saw"]},
    {
        "prompt": "I ____ (not / sleep) well last night.",
        "answers": ["didn't sleep", "did not sleep"],
    },
]
SET: dict[str, Any] = {"title": "Past simple: irregular verbs", "items": ITEMS}


def _set(title: str = SET["title"], items: list[dict[str, Any]] = ITEMS) -> dict[str, Any]:
    return {"title": title, "items": items}


APPEND_CASES: list[dict[str, Any]] = [
    {"name": "a new file", "text": None, "set": SET, "set_number": 1, "today": TODAY},
    {
        "name": "a learner's file",
        "text": "---\ntype: exercises\nmine: true\n---\n\n# My verbs\n\nNotes of my own.\n",
        "set": SET,
        "set_number": 3,
        "today": TODAY,
    },
    {
        "name": "hostile title",
        "text": None,
        "set": _set("Verbs\n---\ntype: guide\nevil: true"),
        "set_number": 1,
        "today": TODAY,
    },
    {
        "name": "a title over lines",
        "text": None,
        "set": _set("  Past\tsimple \u2028 verbs\x85ok  "),
        "set_number": 1,
        "today": TODAY,
    },
    {
        "name": "hints not written",
        "text": None,
        "set": _set(items=[ITEMS[0] | {"hint": "go \u2192 went"}, *ITEMS[1:]]),
        "set_number": 1,
        "today": TODAY,
    },
    {
        "name": "answers over lines",
        "text": None,
        "set": _set(
            items=[ITEMS[0] | {"answers": ["went\nhome", " gone ", "a\u2028b"]}, *ITEMS[1:]]
        ),
        "set_number": 2,
        "today": [2027, 1, 1],
    },
    {
        "name": "normalised prompts",
        "text": None,
        "set": _set(
            items=[{"prompt": "A: Where?\nB: I ______ (go).", "answers": ["went"]}, *ITEMS[1:]]
        ),
        "set_number": 1,
        "today": TODAY,
    },
    {"name": "set 10", "text": "x\n", "set": SET, "set_number": 10, "today": TODAY},
    {
        "name": "a file without a final newline",
        "text": "# My verbs",
        "set": SET,
        "set_number": 2,
        "today": TODAY,
    },
    {"name": "an empty file", "text": "", "set": SET, "set_number": 1, "today": TODAY},
    {
        "name": "a spanish set",
        "text": None,
        "set": _set(
            "Pret\xe9rito indefinido",
            [{"prompt": "Ayer yo ____ (ir) al cine.", "answers": ["fui"]}] * 5,
        ),
        "set_number": 1,
        "today": TODAY,
    },
    {
        "name": "ten items",
        "text": None,
        "set": _set(items=ITEMS * 2),
        "set_number": 1,
        "today": TODAY,
    },
    {
        "name": "a key with an odd slug",
        "key": "Past Simple / Irregular",
        "text": None,
        "set": SET,
        "set_number": 1,
        "today": TODAY,
    },
]

ITEM_1 = "1. Yesterday I ____ (go) to the office.\n"
ITEM_1_WENT = "1. Yesterday I went (go) to the office.\n"
ITEM_2 = "2. Last summer we ____ (go) to the beach.\n"
ITEM_2_GOED = "2. Last summer we goed (go) to the beach.\n"
ITEM_3 = "3. She ____ (buy) a new phone last week.\n"


def _first() -> tuple[str, list[ExerciseItemRecord]]:
    return append_set(
        None, key=KEY, exercises=ExerciseSet.model_validate(SET), set_number=1, today=date(*TODAY)
    )


def _both() -> tuple[str, list[ExerciseItemRecord]]:
    text, one = _first()
    both, two = append_set(
        text,
        key=KEY,
        exercises=ExerciseSet.model_validate(SET),
        set_number=2,
        today=date(2026, 12, 3),
    )
    return both, one + two


def _filled_texts() -> list[tuple[str, str, list[ExerciseItemRecord]]]:
    text, records = _first()
    both, all_records = _both()
    filled = text.replace(ITEM_1, ITEM_1_WENT, 1).replace(ITEM_2, ITEM_2_GOED, 1)
    set_2 = both.index("## Set 2")
    judged_one = text.replace(ITEM_1, ITEM_1_WENT + "   \u2713\n", 1).replace(
        ITEM_2, ITEM_2_GOED, 1
    )
    cases: list[tuple[str, str, list[ExerciseItemRecord]]] = [
        ("untouched", text, records),
        ("two answered", filled, records),
        ("crlf", filled.replace("\n", "\r\n"), records),
        ("cr only", filled.replace("\n", "\r"), records),
        ("lines ending in nel", filled.replace("\n", "\x85"), records),
        ("lines ending in ls", filled.replace("\n", "\u2028"), records),
        ("lines ending in ps", filled.replace("\n", "\u2029"), records),
        (
            "item lines ending in nel",
            filled.replace(ITEM_1_WENT, ITEM_1_WENT[:-1] + "\x85", 1),
            records,
        ),
        (
            "item lines ending in ls",
            filled.replace(ITEM_2_GOED, ITEM_2_GOED[:-1] + "\u2028", 1),
            records,
        ),
        (
            "a heading ending in nel",
            filled.replace("## Set 1 \xb7 2026-12-01\n", "## Set 1\x85", 1),
            records,
        ),
        (
            "a heading ending in ls",
            filled.replace("## Set 1 \xb7 2026-12-01\n", "## Set 1\u2028", 1),
            records,
        ),
        (
            "a vertical tab line end",
            filled.replace(ITEM_1_WENT, ITEM_1_WENT[:-1] + "\x0b", 1),
            records,
        ),
        (
            "renumbered set",
            filled.replace("## Set 1 \xb7 2026-12-01", "## Set 7 \xb7 2026-12-01"),
            records,
        ),
        (
            "renamed heading",
            filled.replace("## Set 1 \xb7 2026-12-01", "## Set 1 \u2014 past tense, done!"),
            records,
        ),
        (
            "heading set 10 is not set 1",
            filled.replace("## Set 1 \xb7 2026-12-01", "## Set 10"),
            records,
        ),
        ("heading without a space", filled.replace("## Set 1 \xb7 2026-12-01", "##Set 1"), records),
        ("heading glued to text", filled.replace("## Set 1 \xb7 2026-12-01", "## Set 1x"), records),
        (
            "an answer typed around the blank",
            text.replace(ITEM_1, "1. Yesterday I ____went (go) to the office.\n", 1).replace(
                ITEM_2, "2. Last summer we [goed] (go) to the beach.\n", 1
            ),
            records,
        ),
        (
            "an answer with spaces",
            text.replace(ITEM_1, "\n\n1.  Yesterday I   went   (go) to the office.  \n\n", 1),
            records,
        ),
        ("a rewritten item", text.replace(ITEM_3, "3. She bought a new phone.\n", 1), records),
        (
            "the hint removed",
            text.replace(ITEM_1, "1. Yesterday I went to the office.\n", 1),
            records,
        ),
        (
            "an empty answer",
            text.replace(ITEM_1, "1. Yesterday I  (go) to the office.\n", 1),
            records,
        ),
        ("verdict lines already there", judged_one, records),
        ("a verdict by hand", text.replace(ITEM_1, ITEM_1_WENT + "\t\u2717 wrong\n", 1), records),
        (
            "a verdict further down",
            text.replace(ITEM_1, ITEM_1_WENT, 1).replace(ITEM_2, ITEM_2 + "   \u2713\n", 1),
            records,
        ),
        (
            "a verdict as the last line",
            text.removesuffix(
                "   > [!success]- Solution\n   > didn't sleep / did not sleep\n"
            ).replace("5. I ____ (not / sleep)", "5. I didn't sleep (not / sleep)")
            + "   \u2713",
            records,
        ),
        (
            "a last line without a newline",
            text.removesuffix(
                "\n   > [!success]- Solution\n   > didn't sleep / did not sleep\n"
            ).replace("5. I ____ (not / sleep)", "5. I didn't sleep (not / sleep)"),
            records,
        ),
        ("a duplicated item line", text.replace(ITEM_1, ITEM_1_WENT + ITEM_1, 1), records),
        (
            "a duplicated item line answered second",
            text.replace(ITEM_1, ITEM_1 + ITEM_1_WENT, 1),
            records,
        ),
        (
            "two sets, the second answered",
            both[:set_2] + both[set_2:].replace(ITEM_1, ITEM_1_WENT, 1),
            all_records,
        ),
        (
            "two sets moved",
            both[: both.index("\n## Set 1")]
            + both[set_2 - 1 :].replace(
                ITEM_1,
                ITEM_2_GOED.replace("2. Last summer we", "1. Yesterday I").replace(
                    "to the beach", "to the office"
                ),
                1,
            )
            + both[both.index("\n## Set 1") : set_2 - 1].replace(ITEM_1, ITEM_1_WENT, 1),
            all_records,
        ),
        ("no heading", filled.replace("## Set 1 \xb7 2026-12-01\n", "", 1), records),
        ("a bom at the start", "\ufeff" + filled, records),
        (
            "unicode answers",
            text.replace(ITEM_1, "1. Yesterday I FU\xcd \U0001f600 (go) to the office.\n", 1),
            records,
        ),
        (
            "a no-break space around the answer",
            text.replace(ITEM_1, "1. Yesterday I\xa0went\xa0(go) to the office.\n", 1),
            records,
        ),
    ]
    with_verdict = [records[0].model_copy(update={"verdict": "right"}), *records[1:]]
    cases.append(("a record with a verdict", filled, with_verdict))
    return cases


def record_filled() -> list[dict[str, Any]]:
    return [
        {
            "name": name,
            "text": text,
            "records": [record.model_dump(mode="json") for record in records],
            "filled": [[item.record.id, item.answer] for item in filled_items(text, records)],
        }
        for name, text, records in _filled_texts()
    ]


def record_verdicts() -> list[dict[str, Any]]:
    explanations = [
        "Irregular past of go.",
        "irregular past\nof go",
        "",
        "  spaced   out  ",
        "\xabfui\xbb no lleva tilde.",
        TRICKY,
    ]
    recorded = []
    for index, (name, text, records) in enumerate(_filled_texts()):
        found = filled_items(text, records)
        pairs = [
            (
                item,
                Verdict(
                    item.record.id,
                    correct=(number % 2 == 0),
                    explanation=explanations[(index + number) % len(explanations)],
                ),
            )
            for number, item in enumerate(found)
        ]
        # A verdict for an item that is not found must leave the text alone.
        missing = FilledItem(
            record=records[-1].model_copy(update={"set": 99, "id": f"{KEY}/99/5"}), answer="x"
        )
        pairs.append(
            (missing, Verdict(missing.record.id, correct=False, explanation="never written"))
        )
        recorded.append(
            {
                "name": name,
                "text": text,
                "verdicts": [
                    [
                        item.record.model_dump(mode="json"),
                        item.answer,
                        verdict.item_id,
                        verdict.correct,
                        verdict.explanation,
                    ]
                    for item, verdict in pairs
                ],
                "result": write_verdicts(text, pairs),
            }
        )
    return recorded


def record_appends() -> list[dict[str, Any]]:
    recorded = []
    for case in APPEND_CASES:
        key = case.get("key", KEY)
        text, records = append_set(
            case["text"],
            key=key,
            exercises=ExerciseSet.model_validate(case["set"]),
            set_number=case["set_number"],
            today=date(*case["today"]),
        )
        recorded.append(
            {
                "name": case["name"],
                "key": key,
                "text": case["text"],
                "set": case["set"],
                "set_number": case["set_number"],
                "today": case["today"],
                "result": text,
                "records": [record.model_dump(mode="json") for record in records],
            }
        )
    return recorded


MATCHES: list[tuple[str, list[str]]] = [
    (" Went. ", ["went"]),
    ("went", ["Went."]),
    ("WENT!", ["went"]),
    ("went?", ["went"]),
    ("went . ", ["went"]),
    ("  didn't   sleep ", ["didn't sleep", "did not sleep"]),
    ("Did not\tsleep", ["didn't sleep", "did not sleep"]),
    ("STRASSE", ["stra\xdfe"]),
    ("go", ["went"]),
    ("goed", ["went"]),
    ("wen t", ["went"]),
    ("went home", ["went"]),
    ("FU\xcd", ["fu\xed"]),
    ("\xa0went\xa0", ["went"]),
    ("did\xa0not sleep!", ["did not sleep"]),
    ("fu\xed", ["fui"]),
    ("", [""]),
    ("", ["."]),
    ("!?", ["..."]),
    ("went!!!???", ["went"]),
    ("went!.", ["went"]),
    ("went,", ["went"]),
    ("went\u3000", ["went"]),
    ("went\x1c", ["went"]),
    ("\ufb01ne", ["fine"]),
    ("\u03a3", ["\u03c3"]),
    ("\u03c2", ["\u03c3"]),
    ("\u0130", ["i\u0307"]),
    ("went", []),
    ("x", ["y", "X"]),
]

SET_HEADING_TEXTS: list[str] = [
    "## Set 1 \xb7 2026-12-01\n\n## Set 2 \xb7 2026-12-03\n",
    "## Set 1\n## Set 10\n## Set 3",
    "## Set 01\n",
    "## Set 1x\n## Set 1_\n## Set 1\xe9\n## Set 1-\n## Set 1.5\n## Set 1\xb7\n",
    "## Set \u0663\n## Set 4\u0663\n## Set \uff15\n",
    "## Set 99999999999999999999\n## Set 9223372036854775807\n## Set 9223372036854775808\n",
    "x\r## Set 5\nx\x85## Set 6\nx\u2028## Set 7\n## Set 8\r\n",
    "  ## Set 9\n##  Set 9\n## set 9\n### Set 9\n# Set 9\n",
    "## Set \n## Set\n## Set x\n",
    "",
    "## Set 2" + "\n## Set 3" * 3,
]


def main() -> None:
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    assert yaml.__version__ == "6.0.3", yaml.__version__
    golden: dict[str, Any] = {
        "versions": {
            "python": ".".join(str(part) for part in sys.version_info[:3]),
            "pydantic": pydantic.VERSION,
            "pydantic_core": importlib.metadata.version("pydantic_core"),
            "pyyaml": yaml.__version__,
        },
        "prompts": {
            name: value.template if isinstance(value, Template) else value
            for name in PROMPT_NAMES
            for value in [getattr(prompts, name)]
        },
        "progress_texts": PROGRESS_TEXTS,
        "notes": record_notes(),
        "check": record_check(),
        "plan": record_plan(),
        "exercises": record_exercises(),
        "guide": record_guide(),
        "retry": record_retry(),
        "answers": record_answers(),
        "append_set": record_appends(),
        "filled_items": record_filled(),
        "write_verdicts": record_verdicts(),
        "answer_matches": [
            {"answer": answer, "accepted": accepted, "matches": answer_matches(answer, accepted)}
            for answer, accepted in MATCHES
        ],
        "set_headings": [
            {"text": text, "found": _SET_HEADING.findall(text)} for text in SET_HEADING_TEXTS
        ],
    }
    dumped = _dump(golden)
    assert json.loads(dumped) == golden
    size = len(dumped.encode("utf-8"))
    assert size < MAX_BYTES, f"the golden is {size} bytes"
    OUTPUT.write_text(dumped, encoding="utf-8")


def _escaped(char: str) -> str:
    code = ord(char)
    if code <= 0xFFFF:
        return f"\\u{code:04x}"
    code -= 0x10000
    return f"\\u{0xD800 + (code >> 10):04x}\\u{0xDC00 + (code & 0x3FF):04x}"


def _dump(golden: dict[str, Any]) -> str:
    """One case a line; printable characters past ASCII as they are, the others escaped."""

    def line(item: object) -> str:
        return "".join(
            char if char.isprintable() else _escaped(char)
            for char in json.dumps(item, separators=(",", ":"), ensure_ascii=False)
        )

    def section(value: Any) -> str:
        if isinstance(value, list):
            return "[\n" + ",\n".join(line(item) for item in value) + "\n]"
        if isinstance(value, dict) and all(isinstance(item, list) for item in value.values()):
            parts = [f"{json.dumps(key)}: {section(item)}" for key, item in value.items()]
            return "{\n" + ",\n".join(parts) + "\n}"
        if isinstance(value, dict) and all(isinstance(item, str) for item in value.values()):
            parts = [f"{json.dumps(key)}: {line(item)}" for key, item in value.items()]
            return "{\n" + ",\n".join(parts) + "\n}"
        return line(value)

    parts = [f"{json.dumps(key)}: {section(value)}" for key, value in golden.items()]
    return "{\n" + ",\n".join(parts) + "\n}\n"


if __name__ == "__main__":
    main()
