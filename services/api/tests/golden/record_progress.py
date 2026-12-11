"""Record `progress.json`: `progress.md` and the tutor's memory as the Python api reads, writes
and builds them (`vt_api.domain.notebook.progress` and `vt_api.domain.notebook.memory`), for
`services/api/tests/notebook_progress.rs`. YAML is read by `frontmatter._safe_load` (libyaml
0.2.5, then pure PyYAML) and written by its `_dump`; the models are pydantic 2.14.1's.

Run from the repository root with the repository's virtual environment, then commit both files:

    .venv/bin/python -I services/api/tests/golden/record_progress.py

The sections:
- `versions`: PyYAML's, pydantic's and Python's.
- `constants`: `PROGRESS_BODY`, `GOAL_TITLE_MAX` and `MEMORY_MAX_CHARS`.
- `scenarios`: the passes every file of `files` goes through: `name`, `ops`, `wrote`, `today` and
  `now`.
- `files`: `progress.md` texts as a learner or the api left them: `name`, `text`, `read` (what
  `read_progress` gave: `data`, or `error`) and `passes`, one per scenario, in order:
  `apply_progress`'s `written` text and `owned` (the `AgentWrote` it returned), or `error`. Topics:
  the frame (fences, Python's line breaks after `---`, no closing line, a BOM), the `type`,
  front matters that are not mappings or not YAML, goals as strings, ints, lists and Obsidian's
  empty properties, goal fields of every type, dates and datetimes as YAML values and as strings
  (`since`, `updated`), extras of every YAML type at the top and inside goals, the learner's
  edits to focus and advice, layouts `set_keys` cuts or rewrites whole, and exceptions Python
  lets out.
- `apply`: more passes, each with its own `text` (null: no file yet), `ops`, `wrote`, `today` and
  `now`: model text, titles cut to 200 characters and stripped as Python strips, casefolded
  duplicates, closes, ownership across passes, and clocks with odd offsets.
- `ops`: YAML texts read by `_safe_load`, then `ProgressOps.model_validate`: `ops`, or `errors`,
  every error's `loc`, `type` and `msg` in pydantic's order.
- `memory`: `memory_block(progress, counts, last_summary)`: `progress` (null, or `goals` as
  `[title, status]` and `focus`), `counts` as `[key, label, sessions]`, `summary`, and the
  `block`. A `focus` or `summary` is a list of `[text, times]` pieces, joined (null: `None`).

The formats:
- `data`: `goals` (each `id`, `title`, `status`, `since` and `extra`), `focus`, `advice`,
  `updated` and `extra` (`model_extra`, as `[key, value]` pairs in order). `type` is always
  `progress`, checked here.
- `ops`: `add_goals`, `close_goals` as `[id, status]` pairs, `focus` and `advice` (null: `None`).
  `wrote` and `owned`: `focus` and `advice` (null: `None`).
- A date is `[y, m, d]`; a datetime `{"naive": [y, m, d, H, M, S, us], "offset": <seconds east
  of UTC, or null>}`.
- A value is tagged as in `frontmatter.json`: `null`, a bool, a string and a list are
  themselves; the rest are `{"int": "<digits>"}`, `{"float": "<repr>"}`, `{"binary": "<hex>"}`,
  `{"date": [y, m, d]}`, `{"datetime": ...}`, `{"map": [[k, v], ...]}`, `{"set": [...]}` (sorted
  by their JSON: the order is not Python's) and `{"pairs": [[k, v], ...]}`. A collection met
  again inside itself is `{"recursive": null}`.
- An error is `{"class": "BrokenProgressError", "message": ..., "line": ...}`, or for any other
  exception `{"class": <its class>, "str": <its str()>}`: one Python lets out of
  `read_progress` and `apply_progress` (`ValueError`, `KeyError`, ... from a YAML constructor),
  or `RecursionError` from writing a value that holds itself.

Left out, and pinned by the Rust tests as rulings: an alias bomb (Python's `model_dump` and
`safe_dump` expand it and never finish), and a front matter nested past 1000 levels.
"""

import json
import sys
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

import pydantic
import yaml
from pydantic import ValidationError

from vt_api.domain.notebook.frontmatter import _safe_load, split_front_matter
from vt_api.domain.notebook.memory import MEMORY_MAX_CHARS, memory_block
from vt_api.domain.notebook.mistakes import KeyCount
from vt_api.domain.notebook.progress import (
    GOAL_TITLE_MAX,
    PROGRESS_BODY,
    AgentWrote,
    BrokenProgressError,
    Goal,
    ProgressData,
    ProgressOps,
    apply_progress,
    read_progress,
)

OUTPUT = Path(__file__).with_name("progress.json")

BUENOS_AIRES = timezone(timedelta(hours=-3))
TODAY = date(2026, 12, 1)
NOW = datetime(2026, 12, 1, 15, 53, 10, tzinfo=BUENOS_AIRES)

SPEC_FOCUS = "Irregular past forms when telling stories."
SPEC_TIP = "Before each answer, think of the verb's past form first."

LEARNER_BODY = (
    "\nThe api keeps goals, focus and advice in the lines above; this space is yours.\n\n"
    "## My own notes\n\n"
    "- [ ] watch one interview video a week  \n"
    "---\n"
    "A rule above, and no newline at the end"
)
BOMB_FREE_SET = "!!set {1, 2, 3}"

# ---------------------------------------------------------------- tagging


def tag(value: object, path: tuple[int, ...] = ()) -> object:
    """A value as JSON (the module's docstring has the tags)."""
    if value is None or isinstance(value, bool | str):
        return value
    if isinstance(value, int):
        return {"int": str(value)}
    if isinstance(value, float):
        return {"float": repr(value)}
    if isinstance(value, bytes):
        return {"binary": value.hex()}
    if isinstance(value, datetime):
        return {"datetime": datetime_json(value)}
    if isinstance(value, date):
        return {"date": date_json(value)}
    if id(value) in path:
        return {"recursive": None}
    inner = (*path, id(value))
    if isinstance(value, dict):
        return {"map": [[tag(key, inner), tag(item, inner)] for key, item in value.items()]}
    if isinstance(value, set):
        items = [tag(item, inner) for item in value]
        return {"set": sorted(items, key=lambda item: json.dumps(item, sort_keys=True))}
    if isinstance(value, list):
        if any(isinstance(item, tuple) for item in value):
            return {"pairs": [[tag(key, inner), tag(item, inner)] for key, item in value]}
        return [tag(item, inner) for item in value]
    msg = f"a value the recorder does not tag: {value!r}"
    raise TypeError(msg)


def date_json(value: date) -> list[int]:
    return [value.year, value.month, value.day]


def datetime_json(value: datetime) -> dict[str, object]:
    offset = value.utcoffset()
    if offset is not None:
        assert offset.microseconds == 0, value
    return {
        "naive": [
            value.year,
            value.month,
            value.day,
            value.hour,
            value.minute,
            value.second,
            value.microsecond,
        ],
        "offset": None if offset is None else int(offset.total_seconds()),
    }


def extra_json(extra: dict[str, Any] | None) -> list[list[object]]:
    return [[key, tag(value)] for key, value in (extra or {}).items()]


def goal_json(goal: Goal) -> dict[str, object]:
    return {
        "id": goal.id,
        "title": goal.title,
        "status": goal.status,
        "since": None if goal.since is None else date_json(goal.since),
        "extra": extra_json(goal.model_extra),
    }


def data_json(data: ProgressData) -> dict[str, object]:
    assert data.type == "progress", data
    return {
        "goals": [goal_json(goal) for goal in data.goals],
        "focus": data.focus,
        "advice": list(data.advice),
        "updated": None if data.updated is None else datetime_json(data.updated),
        "extra": extra_json(data.model_extra),
    }


def raised(error: Exception) -> dict[str, object]:
    if isinstance(error, BrokenProgressError):
        return {"class": "BrokenProgressError", "message": error.message, "line": error.line}
    return {"class": type(error).__name__, "str": str(error)}


def wrote_json(wrote: AgentWrote) -> dict[str, object]:
    return {
        "focus": wrote.focus,
        "advice": None if wrote.advice is None else list(wrote.advice),
    }


# ---------------------------------------------------------------- passes


class Pass:
    """`apply_progress`'s arguments, as given and as JSON."""

    def __init__(
        self,
        *,
        add: list[str] | None = None,
        close: list[tuple[str, str]] | None = None,
        focus: str | None = None,
        advice: list[str] | None = None,
        wrote: tuple[str | None, tuple[str, ...] | None] = (None, None),
        today: date = TODAY,
        now: datetime = NOW,
    ) -> None:
        self.ops = ProgressOps.model_validate(
            {
                "add_goals": add or [],
                "close_goals": [{"id": i, "status": s} for i, s in close or []],
                "focus": focus,
                "advice": advice,
            }
        )
        self.wrote = AgentWrote(focus=wrote[0], advice=wrote[1])
        self.today = today
        self.now = now

    def json(self) -> dict[str, object]:
        return {
            "ops": {
                "add_goals": list(self.ops.add_goals),
                "close_goals": [[close.id, close.status] for close in self.ops.close_goals],
                "focus": self.ops.focus,
                "advice": None if self.ops.advice is None else list(self.ops.advice),
            },
            "wrote": wrote_json(self.wrote),
            "today": date_json(self.today),
            "now": datetime_json(self.now),
        }


def body_of(text: str | None) -> str:
    if text is None:
        return PROGRESS_BODY
    return split_front_matter(text)[1]


def record_pass(text: str | None, given: Pass) -> dict[str, object]:
    try:
        written, owned = apply_progress(
            text, given.ops, wrote=given.wrote, today=given.today, now=given.now
        )
    except Exception as error:
        return {"error": raised(error)}
    # The anti-goal, checked on every pass Python wrote: the learner's body is kept. (The file
    # does not always read again: an `updated` whose offset has seconds is refused by pydantic.)
    assert split_front_matter(written)[1] == body_of(text), (text, written)
    return {"written": written, "owned": wrote_json(owned)}


def record_read(text: str) -> dict[str, object]:
    try:
        data = read_progress(text)
    except Exception as error:
        answer = raised(error)
        # Reading never recursed: only writing a value that holds itself does.
        assert answer["class"] != "RecursionError", text
        return {"error": answer}
    return {"data": data_json(data)}


SCENARIOS: list[tuple[str, Pass]] = [
    ("nothing to do", Pass()),
    (
        "every operation, nothing written before",
        Pass(
            add=["Order food in a restaurant", "LEARN PHRASAL VERBS"],
            close=[("g1", "done"), ("g2", "dropped"), ("g9", "done")],
            focus="Past forms.",
            advice=["Tip one", "Tip two"],
        ),
    ),
    (
        "every operation, after the spec's focus and advice",
        Pass(
            add=["Talk about my weekend"],
            close=[("g2", "done"), ("g1", "dropped")],
            focus="Articles before vowels.",
            advice=["Read aloud every day."],
            wrote=(SPEC_FOCUS, (SPEC_TIP,)),
        ),
    ),
    (
        "emptied by the model, after the learner's own",
        Pass(focus="", advice=[], wrote=("Mine", ("Read aloud every day",))),
    ),
]

# ---------------------------------------------------------------- files


def _file(front: str, body: str = PROGRESS_BODY) -> str:
    return f"---\n{front}---\n{body}"


def _goal(fields: str) -> str:
    """`progress.md` with one goal of these fields (each line ending in a newline)."""
    return _file("type: progress\ngoals:\n  - " + fields.replace("\n", "\n    ").rstrip() + "\n")


SPEC = _file(
    "type: progress\n"
    "goals:\n"
    "  - id: g1\n"
    "    title: Hold a 15-minute job interview in English\n"
    "    status: active        # active | done | dropped\n"
    "    since: 2026-12-01\n"
    f"focus: {SPEC_FOCUS}\n"
    "advice:\n"
    f"  - {SPEC_TIP}\n"
    "updated: 2026-12-01T15:53:10-03:00\n"
)

TWO_GOALS = _file(
    "type: progress\n"
    "goals:\n"
    "  - id: g1\n"
    "    title: Hold a 15-minute job interview in English\n"
    "    status: done\n"
    "    since: 2026-11-20\n"
    "  - id: g2\n"
    "    title: Tell stories about my weekend\n"
    "    status: active\n"
    "    since: 2026-11-25\n"
    "focus: Irregular past forms when telling stories.\n"
    "updated: 2026-11-25T10:00:00-03:00\n"
)

OBSIDIAN_FRONT = (
    "# Edited in Obsidian\n"
    "type: progress\n"
    "tags: [english, learning]\n"
    "aliases:\n"
    "  - My progress\n"
    'goals: ["Learn phrasal verbs"]\n'
    "\n"
    "# my own words, mine to change\n"
    "focus: Articles before vowels   # mine\n"
    "advice:\n"
    "  - Read aloud every day\n"
    "mood: 18:30\n"
    "reviewed: no\n"
    "updated: 2026-11-30T10:00:00-03:00\n"
)

FRAMES: list[tuple[str, str]] = [
    ("the spec's example", SPEC),
    ("the spec's example with the learner's body", SPEC.replace(PROGRESS_BODY, LEARNER_BODY)),
    ("two goals, one closed", TWO_GOALS),
    ("obsidian", _file(OBSIDIAN_FRONT, LEARNER_BODY)),
    ("an empty text", ""),
    ("notes and no front matter", "Just my notes\n"),
    ("a BOM before the fence", "\ufeff---\ntype: progress\n---\nbody\n"),
    ("an empty front matter", "---\n---\n"),
    ("an empty front matter, no newline at the end", "---\n---"),
    ("a fence alone", "---"),
    ("a fence and a newline", "---\n"),
    ("no closing line", "---\ntype: progress\ngoals: [Learn]\n" + PROGRESS_BODY),
    (
        "no closing line, a done goal",
        "---\ntype: progress\ngoals:\n"
        "  - id: g1\n    title: Hold a job interview\n    status: done\n    since: 2026-11-20\n"
        + PROGRESS_BODY,
    ),
    ("no closing line, CRLF", "---\r\ntype: progress\r\nfocus: Mine\r\n"),
    ("CR line ends", "---\rtype: progress\rfocus: Mine\r---\rbody\r"),
    ("a closing line with a space after it", "---\ntype: progress\n--- \nbody\n"),
    ("an opening line with a space after it", "--- \ntype: progress\n---\nbody\n"),
    ("four dashes", "----\ntype: progress\n----\nbody\n"),
    ("an indented fence", "  ---\ntype: progress\n---\nbody\n"),
    ("a closing line and nothing after it", "---\ntype: progress\n---"),
    ("fences in the body", "---\ntype: progress\n---\n---\nnot: yaml\n---\n"),
    ("the closing line ends in CR", "---\nfocus: Mine\r---\nbody"),
    ("CRLF throughout", "---\r\ntype: progress\r\ngoals:\r\n  - Learn\r\n---\r\n\r\nMine.\r\n"),
    ("a document end marker", _file("type: progress\nfocus: Mine\n...\n")),
    ("only a comment", _file("# nothing yet\n")),
    ("blank lines", _file("\n\n")),
    ("null", _file("~\n")),
    ("an empty mapping", _file("{}\n")),
    ("a flow mapping", _file("{type: progress, focus: Mine, goals: [Learn]}\n")),
]
FRAMES += [
    (f"fence then {name}", f"---{char}type: progress{char}---{char}body")
    for name, char in [
        ("vt", "\x0b"),
        ("ff", "\x0c"),
        ("fs", "\x1c"),
        ("gs", "\x1d"),
        ("rs", "\x1e"),
        ("nel", "\x85"),
        ("ls", "\u2028"),
        ("ps", "\u2029"),
        ("us, no line break", "\x1f"),
    ]
]

TYPES: list[tuple[str, str]] = [
    ("no type", _file("focus: Mine\n")),
    ("type other", _file("type: other\n")),
    ("type Progress", _file("type: Progress\n")),
    ("type null", _file("type:\n")),
    ("type a list", _file("type: [progress]\n")),
    ("type quoted", _file("'type': \"progress\"\n")),
    ("type twice", _file("type: other\nfocus: Mine\ntype: progress\n")),
    ("type last", _file("focus: Mine\nadvice: [Tip]\ntype: progress\n")),
]

NOT_MAPPINGS: list[tuple[str, str]] = [
    ("a list", _file("- type\n- progress\n")),
    ("a string", _file("just text\n")),
    ("an int", _file("42\n")),
    ("an empty list", _file("[]\n")),
    ("a date", _file("2026-12-01\n")),
]

BROKEN: list[tuple[str, str]] = [
    ("an unclosed list", _file("type: progress\ngoals: [\n")),
    ("an unclosed list, a key after it", _file("goals: [a, b\nfocus: x\n")),
    ("an unclosed quote", _file("type: progress\nfocus: 'unclosed\n")),
    ("a tab before a key", _file("type: progress\n\tfocus: tab\n")),
    ("two colons", _file("type: progress\nfocus: a: b\n")),
    ("an undefined alias", _file("type: progress\nfocus: *mine\n")),
    ("a bad indent", _file("type: progress\nfocus: x\n  bad: y\n")),
    ("an unhashable key", _file("type: progress\n? [a, b]\n: c\n")),
    ("a control character", _file("type: progress\nfocus: \x07\n")),
    ("a goal list broken on line 5", _file("type: progress\ngoals:\n  - Learn\n - Order\n")),
    ("a broken line late", _file("type: progress\nfocus: x\nadvice:\n  - a\n  - b\n  c: [\n")),
]

GOALS: list[tuple[str, str]] = [
    ("goals: with nothing after it", _file("type: progress\ngoals:\nfocus:\nadvice:\n")),
    ("goals null, advice tilde", _file("type: progress\ngoals: null\nadvice: ~\n")),
    ("goals empty", _file("type: progress\ngoals: []\n")),
    ("goals an empty string", _file("type: progress\ngoals: ''\n")),
    ("goals a string", _file("type: progress\ngoals: Learn phrasal verbs\n")),
    ("goals an int", _file("type: progress\ngoals: 3\n")),
    ("goals a bool", _file("type: progress\ngoals: yes\n")),
    ("goals a date", _file("type: progress\ngoals: 2026-12-01\n")),
    ("goals a mapping", _file("type: progress\ngoals:\n  goal: Learn phrasal verbs\n")),
    ("goals a set of one", _file("type: progress\ngoals: !!set {Learn phrasal verbs}\n")),
    ("goals an omap", _file("type: progress\ngoals: !!omap [{a: 1}]\n")),
    ("goals pairs", _file("type: progress\ngoals: !!pairs [{a: 1}, {a: 2}]\n")),
    ("goals empty pairs", _file("type: progress\ngoals: !!pairs []\n")),
    ("goals binary", _file("type: progress\ngoals: !!binary SGVsbG8=\n")),
    ("a goal an int", _file("type: progress\ngoals: [3]\n")),
    ("a goal a float", _file("type: progress\ngoals: [3.5]\n")),
    ("a goal a bool", _file("type: progress\ngoals: [true]\n")),
    ("a goal null", _file("type: progress\ngoals: [null]\n")),
    ("a goal a list", _file("type: progress\ngoals:\n  - [Learn, phrasal verbs]\n")),
    ("a goal a date", _file("type: progress\ngoals: [2026-12-01]\n")),
    ("a goal binary", _file("type: progress\ngoals: [!!binary SGVsbG8=]\n")),
    ("a plain string goal", _file('type: progress\ngoals: ["Learn phrasal verbs"]\n')),
    ("plain string goals", _file('type: progress\ngoals: ["Learn phrasal verbs", "Order food"]\n')),
    ("an empty plain string goal", _file("type: progress\ngoals:\n  - ''\n")),
    ("a plain string goal of spaces", _file("type: progress\ngoals:\n  - '  '\n")),
    ("a plain string goal with spaces around", _file("type: progress\ngoals: [' Learn ']\n")),
    ("a plain string goal of 200", _file(f"type: progress\ngoals: [{'x' * 200}]\n")),
    ("a plain string goal of 201", _file(f"type: progress\ngoals: [{'x' * 201}]\n")),
    ("a goal of 200 accented", _file(f"type: progress\ngoals: [{'é' * 200}]\n")),
    ("a goal of 201 accented", _file(f"type: progress\ngoals: [{'é' * 201}]\n")),
    ("a goal of 200 emoji", _file(f"type: progress\ngoals: [{'😀' * 200}]\n")),
    ("a plain string goal with a colon", _file("type: progress\ngoals: ['Talk: jobs']\n")),
    ("goals equal under casefold", _file("type: progress\ngoals: [Learn, LEARN, Straße]\n")),
    ("a title of 201", _goal(f"title: {'x' * 201}\n")),
    ("a title empty", _goal("title: ''\n")),
    ("a title null", _goal("title:\n")),
    ("a title an int", _goal("title: 3\n")),
    ("a title a bool", _goal("title: yes\n")),
    ("a title a date", _goal("title: 2026-12-01\n")),
    ("a title a list", _goal("title: [a]\n")),
    ("a title binary", _goal("title: !!binary SGVsbG8=\n")),
    ("a title binary not UTF-8", _goal("title: !!binary /w==\n")),
    ("a title missing", _goal("id: g1\n")),
    ("a goal empty", _file("type: progress\ngoals: [{}]\n")),
    ("an id an int", _goal("id: 1\ntitle: T\n")),
    ("an id null", _goal("id:\ntitle: T\n")),
    ("an id empty", _goal("id: ''\ntitle: T\n")),
    ("an id g7", _goal("id: g7\ntitle: T\n")),
    ("an id G1", _file("type: progress\ngoals:\n  - id: G1\n    title: A\n  - title: B\n")),
    (
        "ids repeated",
        _file("type: progress\ngoals:\n  - {id: g1, title: A}\n  - {id: g1, title: B}\n"),
    ),
    (
        "ids filled with the first free one",
        _file(
            "type: progress\n"
            "goals:\n"
            "  - id: g2\n"
            "    title: Hold a job interview\n"
            "  - Learn phrasal verbs\n"
            "  - title: Order food in a restaurant\n"
            "    status: done\n"
        ),
    ),
    ("a status done", _goal("title: T\nstatus: done\n")),
    ("a status dropped", _goal("title: T\nstatus: dropped\n")),
    ("a status Active", _goal("title: T\nstatus: Active\n")),
    ("a status null", _goal("title: T\nstatus:\n")),
    ("a status closed", _goal("title: T\nstatus: closed\n")),
    ("a status an int", _goal("title: T\nstatus: 1\n")),
    ("a key that is an int", _file("type: progress\ngoals:\n  - {title: T, 1: x}\n")),
    ("a key that is null", _file("type: progress\ngoals:\n  - {title: T, null: x}\n")),
    ("a key that is a bool", _file("type: progress\ngoals:\n  - {title: T, true: x}\n")),
    ("a key that is a float", _file("type: progress\ngoals:\n  - {title: T, 1.5: x}\n")),
    ("a key that is a date", _file("type: progress\ngoals:\n  - {title: T, 2026-12-01: x}\n")),
    (
        "many problems, the first one shown",
        _file("type: other\ngoals:\n  - {title: '', status: x, since: y}\n  - 3\nfocus: []\n"),
    ),
    (
        "closed goals",
        _file(
            "type: progress\ngoals:\n"
            "  - id: g1\n    title: Learn phrasal verbs\n    status: done\n"
            "    since: 2026-11-20\n"
            "  - id: g2\n    title: Read a novel\n    status: dropped\n    since: 2026-11-21\n"
        ),
    ),
    (
        "a pass that changes no goal keeps their lines",
        _file(
            "type: progress\n"
            "goals:\n"
            "  # the one that matters\n"
            "  - id: g1\n"
            "    title: Hold a job interview\n"
            "    status: active   # until I get the job\n"
            "    since: 2026-11-20\n"
            "focus: Articles.\n"
        ),
    ),
    (
        "goals of the same day",
        _file(
            "type: progress\ngoals:\n"
            "- id: g1\n  title: Learn phrasal verbs\n  status: active\n  since: 2026-12-01\n"
            "- id: g2\n  title: Order food\n  status: active\n  since: 2026-12-01\n"
        ),
    ),
]

SINCE_VALUES: list[tuple[str, str]] = [
    ("a YAML date", "2026-11-20"),
    ("a quoted date", "'2026-11-20'"),
    ("a date of one-digit month and day", "2026-1-5"),
    ("a quoted date of one-digit month and day", "'2026-1-5'"),
    ("a naive midnight", "2026-11-20T00:00:00"),
    ("a naive midnight with a space", "2026-11-20 00:00:00"),
    ("an aware midnight", "2026-11-20T00:00:00+05:00"),
    ("a midnight in UTC", "2026-11-20 00:00:00Z"),
    ("a time", "2026-11-20T10:00:00"),
    ("a quoted midnight", "'2026-11-20T00:00:00'"),
    ("a quoted time", "'2026-11-20T10:30'"),
    ("an int of digits", "20261120"),
    ("a timestamp at midnight", "1764547200"),
    ("timestamp 0", "0"),
    ("a float", "1.5"),
    ("a float timestamp at midnight", "86400.0"),
    ("a quoted timestamp", "'1764547200'"),
    ("words", "yesterday"),
    ("an empty string", "''"),
    ("a bool", "true"),
    ("null", "null"),
    ("a list", "[]"),
    ("slashes", "2026/11/20"),
    ("a quoted impossible month", "'2026-13-01'"),
    ("a quoted impossible day", "'2026-02-30'"),
    ("year 1", "0001-01-01"),
    ("year 9999", "9999-12-31"),
    ("year 10000", "10000-01-01"),
    ("binary of a date", "!!binary MjAyNi0xMS0yMA=="),
    ("spaces around a quoted date", "' 2026-11-20 '"),
]

UPDATED_VALUES: list[tuple[str, str]] = [
    ("an aware datetime", "2026-12-01T15:53:10-03:00"),
    ("a quoted aware datetime", "'2026-12-01T15:53:10-03:00'"),
    ("a naive datetime with a space", "2026-12-01 15:53:10"),
    ("a datetime with a space before the offset", "2026-12-01T15:53:10 -03:00"),
    ("a datetime in UTC", "2026-12-01T18:53:10Z"),
    ("a lower-case t", "2026-12-01t15:53:10"),
    ("nine digits of a second", "2026-12-01T15:53:10.123456789-03:00"),
    ("a fraction", "2026-12-01T15:53:10.5"),
    ("an offset of hours alone", "2026-12-01T15:53:10+5"),
    ("an offset of 5:45", "2026-12-01T15:53:10+05:45"),
    ("a YAML date", "2026-12-01"),
    ("a quoted date", "'2026-12-01'"),
    ("a timestamp", "1764615190"),
    ("a quoted timestamp", "'1764615190'"),
    ("a float timestamp", "1764615190.5"),
    ("a negative timestamp", "-1"),
    ("a quoted datetime with a space", "'2026-12-01 15:53'"),
    ("a quoted datetime with Z", "'2026-12-01T15:53:10Z'"),
    ("a quoted hour 25", "'2026-12-01T25:00:00'"),
    ("a quoted offset of 24 hours", "'2026-12-01T15:53:10+24:00'"),
    ("words", "now"),
    ("an empty string", "''"),
    ("a bool", "true"),
    ("null", "null"),
    ("a list", "[2026-12-01]"),
    ("binary of a datetime", "!!binary MjAyNi0xMi0wMVQxNTo1MzoxMA=="),
]

DATES: list[tuple[str, str]] = [
    (f"since {name}", _goal(f"id: g1\ntitle: T\nsince: {value}\n")) for name, value in SINCE_VALUES
]
DATES += [
    (f"updated {name}", _file(f"type: progress\nupdated: {value}\nfocus: Mine\n"))
    for name, value in UPDATED_VALUES
]

EXTRA_VALUES: list[tuple[str, str]] = [
    ("a string", "motivated"),
    ("null", ""),
    ("a tilde", "~"),
    ("a bool", "no"),
    ("an int", "42"),
    ("a big int", "123456789012345678901234567890"),
    ("a negative int", "-7"),
    ("an octal int", "0o17"),
    ("a hex int", "0x1F"),
    ("an int with underscores", "1_000"),
    ("a sexagesimal int", "18:30"),
    ("a float", "1.5"),
    ("a float with an exponent", "1.0e+3"),
    ("an exponent without a dot", "1e3"),
    ("nan", ".nan"),
    ("minus infinity", "-.inf"),
    ("minus zero", "-0.0"),
    ("a date", "2026-12-01"),
    ("a naive datetime", "2026-12-01 10:00:00"),
    ("an aware datetime", "2026-12-01T10:00:00+05:30"),
    ("binary", "!!binary SGVsbG8="),
    ("a set of ints", BOMB_FREE_SET),
    ("a set of one string", "!!set {english}"),
    ("an empty set", "!!set {}"),
    ("an omap", "!!omap [{a: 1}, {b: 2}]"),
    ("pairs", "!!pairs [{a: 1}, {a: 2}]"),
    ("an empty omap", "!!omap []"),
    ("a list", "[1, two, 3.0, null]"),
    ("a mapping", "{a: {b: [c]}}"),
    ("an empty list", "[]"),
    ("an empty mapping", "{}"),
    ("a quoted string", "'yes'"),
    ("a multi-line string", "|\n  two\n  lines"),
    ("a string with a comment", "mine   # a comment"),
]

EXTRAS: list[tuple[str, str]] = [
    (f"an extra {name}", _file(f"type: progress\nmine: {value}\nfocus: Mine\n"))
    for name, value in EXTRA_VALUES
]
EXTRAS += [
    (f"a goal's extra {name}", _goal(f"title: T\nmine: {value}\n"))
    for name, value in EXTRA_VALUES
    if "\n" not in value
]
EXTRAS += [
    (
        "a goal's extras before its title, every kind",
        _goal(
            "why: x\ntitle: T\ns: !!set {1, 2}\nb: !!binary SGVsbG8=\np: !!omap [{a: 1}]\n"
            "d: 2026-12-01\nat: 2026-12-01 10:00:00\nl: [1, [2]]\nm: {k: v}\n"
        ),
    ),
    (
        "a goal's extras, kept when the goal is not changed",
        _goal(
            "id: g1\ntitle: T\nstatus: active\nsince: 2026-11-20\n"
            "why: for my new job   # mine\nwhen: 2026-12-24\n"
        ),
    ),
    (
        "the learner's keys",
        _file(
            "type: progress\n"
            "mood: motivated\n"
            "goals:\n"
            "  - id: g1\n"
            "    title: Hold a job interview\n"
            "    why: for my new job\n"
        ),
    ),
    ("keys that print the same", _file("type: progress\n1: int\n'1': str\nfocus: Mine\n")),
    ("a merge key", _file("type: progress\n<<: {mood: merged, focus: Merged}\n")),
    ("an anchor used across keys", _file("type: progress\nmood: &m good\nagain: *m\n")),
    (
        "an anchor used across keys, goals not changed",
        _file(
            "type: progress\nwhen: &d 2026-11-20\n"
            "goals:\n  - id: g1\n    title: T\n    status: active\n    since: *d\n"
        ),
    ),
    ("a flow list over lines", _file("type: progress\ngoals: [\n  Learn,\n  Order\n]\n")),
    ("a value that holds itself", _file("type: progress\nmine: &a [*a]\nfocus: Mine\n")),
    (
        "a value that holds itself, used across keys",
        _file("type: progress\nmine: &a [*a]\nagain: *a\n"),
    ),
    ("a goal's extra that holds itself", _goal("title: T\nmine: &a [1, *a]\n")),
    (
        "a goal's extra that holds itself, the goal not changed",
        _goal("id: g1\ntitle: T\nstatus: active\nsince: 2026-11-20\nmine: &a {k: *a}\n"),
    ),
]
# `!!float nan` is a NaN of its own, not `SafeConstructor.nan_value`: it is unequal to itself.
# Python compares a goal's dump with the goal's own extras, the same objects, so an unchanged
# goal keeps its lines whatever NaN it holds.
EXTRAS += [
    (
        f"a goal's extra {name}, the goal not changed",
        _goal(f"id: g1\ntitle: T   # mine\nstatus: active\nsince: 2026-11-20\nmine: {value}\n"),
    )
    for name, value in [
        ("a fresh nan", "!!float nan"),
        ("a fresh NaN in a list", "[1, !!float NaN]"),
        ("a fresh nan in a mapping", "{k: !!float nan}"),
        ("a fresh nan in a set", "!!set {!!float nan}"),
        ("a fresh nan in an omap", "!!omap [{k: !!float nan}]"),
    ]
]

LEARNER_EDITS: list[tuple[str, str]] = [
    ("focus the learner's", _file("type: progress\nfocus: Mine\n")),
    ("focus quoted", _file('type: progress\nfocus: "B"\n')),
    ("focus empty", _file("type: progress\nfocus: ''\n")),
    ("focus of spaces", _file("type: progress\nfocus: '   '\n")),
    ("focus null", _file("type: progress\nfocus: null\n")),
    ("focus with nothing after it", _file("type: progress\nfocus:\n")),
    ("focus an int", _file("type: progress\nfocus: 3\n")),
    ("focus a bool", _file("type: progress\nfocus: yes\n")),
    ("focus a date", _file("type: progress\nfocus: 2026-12-01\n")),
    ("focus a list", _file("type: progress\nfocus: [a]\n")),
    ("focus binary", _file("type: progress\nfocus: !!binary SGVsbG8=\n")),
    ("focus over two lines", _file("type: progress\nfocus: |\n  two\n  lines\n")),
    ("focus the spec's", _file(f"type: progress\nfocus: {SPEC_FOCUS}\n")),
    ("focus the spec's, with a comment", _file(f"type: progress\nfocus: {SPEC_FOCUS}  # ok\n")),
    ("focus Mine, as the agent wrote it", _file("type: progress\nfocus: Mine\nadvice: []\n")),
    ("advice the learner's", _file("type: progress\nadvice:\n  - My own tip\n")),
    ("advice empty", _file("type: progress\nadvice: []\n")),
    ("advice null", _file("type: progress\nadvice: null\n")),
    ("advice a string", _file("type: progress\nadvice: Read aloud\n")),
    ("advice an int item", _file("type: progress\nadvice: [3]\n")),
    ("advice a null item", _file("type: progress\nadvice: [null]\n")),
    ("advice an empty item", _file("type: progress\nadvice: ['']\n")),
    ("advice of seven", _file("type: progress\nadvice: [a, b, c, d, e, f, g]\n")),
    ("advice a set of one", _file("type: progress\nadvice: !!set {Tip}\n")),
    ("advice the spec's", _file(f"type: progress\nadvice:\n  - {SPEC_TIP}\n")),
    (
        "advice the spec's and another",
        _file(f"type: progress\nadvice:\n  - {SPEC_TIP}\n  - Mine\n"),
    ),
    (
        "advice the learner's own, as scenario 4",
        _file("type: progress\nadvice: [Read aloud every day]\n"),
    ),
    (
        "both the learner's, comments around",
        _file(
            "type: progress\n# mine\nfocus: Mine   # mine\n\n# mine too\n"
            "advice:\n  - Read aloud every day   # mine\n# end\n"
        ),
    ),
    (
        "both the agent's, updated before them",
        _file(
            f"type: progress\nupdated: 2026-11-25T10:00:00-03:00\nfocus: {SPEC_FOCUS}\n"
            f"advice: ['{SPEC_TIP.replace("'", "''")}']\n"
        ),
    ),
]

ESCAPES: list[tuple[str, str]] = [
    ("an impossible since", _goal("title: T\nsince: 2026-02-30\n")),
    ("an impossible month in updated", _file("type: progress\nupdated: 2026-13-01\n")),
    ("an hour 25 in updated", _file("type: progress\nupdated: 2026-12-01T25:00:00\n")),
    ("bool maybe", _file("type: progress\nreviewed: !!bool maybe\n")),
    ("an int of x", _file("type: progress\nmine: !!int x\n")),
    ("4301 digits", _file("type: progress\nmine: " + "1" * 4301 + "\n")),
]

FILES: list[tuple[str, str]] = [
    *FRAMES,
    *TYPES,
    *NOT_MAPPINGS,
    *BROKEN,
    *GOALS,
    *DATES,
    *EXTRAS,
    *LEARNER_EDITS,
    *ESCAPES,
]


def record_files() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    for name, text in FILES:
        read = record_read(text)
        passes = [record_pass(text, given) for _, given in SCENARIOS]
        if "error" in read:
            assert all(one == read for one in passes), name
        cases.append({"name": name, "text": text, "read": read, "passes": passes})
    escaped = [case for case in cases if _error_class(case["read"]) not in {None, "Broken"}]
    assert len(escaped) == len(ESCAPES), [case["name"] for case in escaped]
    return cases


def _error_class(answer: object) -> str | None:
    assert isinstance(answer, dict)
    error = answer.get("error")
    if error is None:
        return None
    assert isinstance(error, dict)
    name = error["class"]
    assert isinstance(name, str)
    return "Broken" if name == "BrokenProgressError" else name


# ---------------------------------------------------------------- more passes

OWNED_SPEC = (SPEC_FOCUS, (SPEC_TIP,))
LEARNERS = _file("type: progress\ngoals: []\n", LEARNER_BODY)
PLAIN = _file('type: progress\ngoals: ["Learn phrasal verbs"]\n')
CLOSED = _file(
    "type: progress\ngoals:\n"
    "  - id: g1\n    title: Learn phrasal verbs\n    status: done\n    since: 2026-11-20\n"
    "  - id: g2\n    title: Read a novel\n    status: dropped\n    since: 2026-11-21\n"
    "  - id: g3\n    title: Order food\n    status: active\n    since: 2026-11-22\n"
)
SELF_GOAL = _file(
    "type: progress\ngoals:\n"
    "  - &g {id: g1, title: T, status: active, since: 2026-11-20, me: *g}   # mine\n"
    "focus: Mine\n"
)


def _at(offset: timedelta, *, micro: int = 0) -> datetime:
    return NOW.replace(tzinfo=timezone(offset), microsecond=micro)


APPLY: list[tuple[str, str | None, Pass]] = [
    ("no file", None, Pass()),
    (
        "no file, every operation",
        None,
        Pass(
            add=["Hold a 15-minute job interview in English"],
            focus=SPEC_FOCUS,
            advice=[SPEC_TIP],
        ),
    ),
    (
        "no file, model text stays a value",
        None,
        Pass(add=["Talk about: my job"], focus="Tenses.\n---\nevil: true\n"),
    ),
    (
        "no file, titles trimmed and empty ones skipped",
        None,
        Pass(add=["   ", "  " + "x" * 250 + "  "]),
    ),
    ("no file, a title with a newline", None, Pass(add=["  Order food in a restaurant \n"])),
    (
        "no file, a close for the goal just added",
        None,
        Pass(add=["Order food"], close=[("g1", "done")]),
    ),
    ("no file, two titles equal under casefold", None, Pass(add=["Order food", "ORDER FOOD"])),
    ("no file, ß and SS", None, Pass(add=["Straße lernen", "STRASSE LERNEN"])),
    ("no file, a cut that ends in spaces", None, Pass(add=["x" * 195 + " " * 10 + "y"])),
    (
        "no file, a cut inside ideographic spaces",
        None,
        Pass(add=["\u3000" * 3 + "x" * 196 + "\u3000" * 8 + "tail"]),
    ),
    (
        "no file, Python's other white space",
        None,
        Pass(add=["\x1c\x1d\x1e\x1f\x85\xa0 Order\u2028\u2029\u200a"]),
    ),
    ("no file, a zero-width space is no white space", None, Pass(add=["\u200bOrder\ufeff"])),
    ("no file, 200 emoji and more", None, Pass(add=["😀" * 250])),
    ("no file, 199 letters and an emoji", None, Pass(add=["x" * 199 + "😀😀"])),
    ("no file, titles YAML would read as other types", None, Pass(add=["null", "2026-12-01"])),
    ("no file, titles YAML would read as other types, 2", None, Pass(add=["yes", "0x1F"])),
    ("no file, titles with YAML's indicators", None, Pass(add=["- item", "#tag: x"])),
    ("no file, titles with YAML's indicators, 2", None, Pass(add=["*alias", "&anchor !tag"])),
    ("no file, an empty focus", None, Pass(focus="")),
    ("no file, an empty advice", None, Pass(advice=[])),
    ("no file, five tips", None, Pass(advice=["1", "2", "3", "4", "5"])),
    ("no file, a long focus", None, Pass(focus="word " * 40)),
    ("no file, a focus of U+2028", None, Pass(focus="a\u2028b")),
    ("no file, today in year 1", None, Pass(add=["Order"], today=date(1, 1, 1))),
    ("no file, today in year 9999", None, Pass(add=["Order"], today=date(9999, 12, 31))),
    ("no file, microseconds", None, Pass(now=_at(timedelta(hours=-3), micro=23_178))),
    ("no file, UTC", None, Pass(now=_at(timedelta(0), micro=999_999))),
    ("no file, +05:45", None, Pass(now=_at(timedelta(hours=5, minutes=45)))),
    ("no file, +14:00", None, Pass(now=_at(timedelta(hours=14)))),
    ("no file, an offset with seconds", None, Pass(now=_at(timedelta(seconds=1172)))),
    ("no file, a negative offset with seconds", None, Pass(now=_at(-timedelta(seconds=1172)))),
    (
        "a learner's file, microseconds",
        LEARNERS,
        Pass(focus="Articles.", now=_at(timedelta(hours=-3), micro=23_178)),
    ),
    (
        "a learner's file, an offset with seconds",
        LEARNERS,
        Pass(add=["Order food"], now=_at(timedelta(seconds=-1172))),
    ),
    ("a learner's file, goals and focus", LEARNERS, Pass(add=["Order food"], focus="Articles.")),
    ("never closes an id given in this pass", PLAIN, Pass(close=[("g1", "done")])),
    (
        "closes skip closed goals and unknown ids",
        CLOSED,
        Pass(close=[("g1", "dropped"), ("g2", "done"), ("g4", "done"), ("G3", "done")]),
    ),
    ("the last close of an id wins", CLOSED, Pass(close=[("g3", "done"), ("g3", "dropped")])),
    ("adds skip closed goals", CLOSED, Pass(add=["LEARN PHRASAL VERBS", "read a NOVEL"])),
    ("adds after closed goals", CLOSED, Pass(add=["Order food", "New one"])),
    (
        "the spec's, owned by the agent",
        SPEC,
        Pass(focus="Articles.", advice=["Tip"], wrote=OWNED_SPEC),
    ),
    ("the spec's, owned by the agent, no operation", SPEC, Pass(wrote=OWNED_SPEC)),
    (
        "the spec's, the learner's focus",
        SPEC,
        Pass(focus="Articles.", advice=["Tip"], wrote=("Something else", (SPEC_TIP,))),
    ),
    (
        "the spec's, the learner's advice",
        SPEC,
        Pass(focus="Articles.", advice=["Tip"], wrote=(SPEC_FOCUS, ("Something else",))),
    ),
    ("the spec's, the agent wrote no advice", SPEC, Pass(advice=["Tip"], wrote=(SPEC_FOCUS, None))),
    (
        "the spec's, the agent wrote empty advice",
        SPEC,
        Pass(advice=["Tip"], wrote=(SPEC_FOCUS, ())),
    ),
    (
        "an empty focus is the agent's to fill",
        _file("type: progress\nfocus: ''\n"),
        Pass(focus="Articles.", wrote=("A", None)),
    ),
    (
        "a focus of spaces is the learner's",
        _file("type: progress\nfocus: ' '\n"),
        Pass(focus="Articles.", wrote=("A", None)),
    ),
    (
        "the agent empties its own focus",
        _file("type: progress\nfocus: A\n"),
        Pass(focus="", wrote=("A", None)),
    ),
    (
        "the same focus again",
        _file("type: progress\nfocus: A\n"),
        Pass(focus="A", wrote=("A", None)),
    ),
    (
        "CRLF, a pass",
        _file(
            "type: progress\r\ngoals:\r\n  - Learn phrasal verbs\r\nfocus: Mine\r\n",
            "\r\nMy notes, written on Windows.\r\n",
        ),
        Pass(add=["Order food"], focus="Agent's."),
    ),
    (
        "obsidian, a pass",
        _file(OBSIDIAN_FRONT, LEARNER_BODY),
        Pass(add=["Order food"], focus="Past forms.", advice=["New tip"]),
    ),
    # A goal mapping that holds itself: its dump holds the same mapping, so a pass that changes
    # no goal keeps its line; one that writes the goals again recursed (a ruling in Rust).
    ("a goal that holds itself, not changed", SELF_GOAL, Pass()),
    ("a goal that holds itself, a focus set", SELF_GOAL, Pass(focus="Articles.")),
    ("a goal that holds itself, a goal added", SELF_GOAL, Pass(add=["Order food"])),
    ("a goal that holds itself, closed", SELF_GOAL, Pass(close=[("g1", "done")])),
    (
        "a goal that holds itself, no id yet",
        _file("type: progress\ngoals:\n  - &g {title: T, me: *g}\n"),
        Pass(),
    ),
]


def record_apply() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    for name, text, given in APPLY:
        cases.append({"name": name, "text": text, **given.json(), **record_pass(text, given)})
    # Ownership across passes, as `test_progress_ownership_across_passes` does it.
    first, wrote = apply_progress(
        None,
        ProgressOps(focus="Articles.", advice=["Tip one"]),
        wrote=AgentWrote(None, None),
        today=TODAY,
        now=NOW,
    )
    learners = first.replace("focus: Articles.\n", "focus: My own focus\n")
    given = Pass(focus="Past forms.", advice=["Tip two"], wrote=(wrote.focus, wrote.advice))
    second = record_pass(learners, given)
    cases.append(
        {"name": "ownership, the learner's focus", "text": learners, **given.json(), **second}
    )
    written = second["written"]
    owned = second["owned"]
    assert isinstance(written, str)
    assert isinstance(owned, dict)
    emptied = written.replace("focus: My own focus\n", "focus:\n")
    advice = owned["advice"]
    assert isinstance(advice, list)
    given = Pass(focus="Word order.", wrote=(owned["focus"], tuple(advice)))
    cases.append(
        {
            "name": "ownership, handed back",
            "text": emptied,
            **given.json(),
            **record_pass(emptied, given),
        }
    )
    return cases


# ---------------------------------------------------------------- ops

OPS: list[tuple[str, str]] = [
    ("empty", "{}\n"),
    ("two goals to add", "add_goals: [a, b]\n"),
    ("three goals to add", "add_goals: [a, b, c]\n"),
    ("three goals to add, one an int", "add_goals: [a, 1, c]\n"),
    ("no goals to add", "add_goals:\n"),
    ("a goal to add as a string", "add_goals: a\n"),
    ("a goal to add an int", "add_goals: [1, a]\n"),
    ("a goal to add null", "add_goals: [a, null]\n"),
    ("goals to add as a set", "add_goals: !!set {a}\n"),
    ("a goal to add as binary", "add_goals: [!!binary SGVsbG8=]\n"),
    ("closes", "close_goals: [{id: g1, status: done}, {id: g2, status: dropped}]\n"),
    ("a close to active", "close_goals: [{id: g1, status: active}]\n"),
    ("a close without a status", "close_goals: [{id: g1}]\n"),
    ("a close without an id", "close_goals: [{status: done}]\n"),
    ("a close with an int id", "close_goals: [{id: 1, status: done}]\n"),
    ("a close as a string", "close_goals: [g1]\n"),
    ("no closes", "close_goals:\n"),
    ("a close with an extra key", "close_goals: [{id: g1, status: done, why: x}]\n"),
    ("a focus", "focus: Past forms.\n"),
    ("a focus null", "focus:\n"),
    ("a focus empty", "focus: ''\n"),
    ("a focus an int", "focus: 3\n"),
    ("a focus a list", "focus: [a]\n"),
    ("five tips", "advice: [a, b, c, d, e]\n"),
    ("six tips", "advice: [a, b, c, d, e, f]\n"),
    ("six tips, ints", "advice: [1, 2, 3, 4, 5, 6]\n"),
    ("advice null", "advice:\n"),
    ("advice empty", "advice: []\n"),
    ("advice a string", "advice: a\n"),
    ("advice an int", "advice: [1]\n"),
    ("an extra key", "mood: x\nfocus: F\n"),
    ("a key that is an int", "1: x\nadd_goals: [a]\n"),
    ("a list", "- a\n"),
    ("a string", "a\n"),
    ("null", "~\n"),
    (
        "everything wrong",
        "add_goals: x\nclose_goals: [{id: 1, status: x}, 3]\nfocus: []\nadvice: x\n",
    ),
    (
        "everything at once",
        "add_goals: [Order food]\nclose_goals: [{id: g1, status: done}]\n"
        "focus: Past forms.\nadvice: [Tip]\n",
    ),
]


def record_ops() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    for name, text in OPS:
        case: dict[str, object] = {"name": name, "text": text}
        try:
            ops = ProgressOps.model_validate(_safe_load(text))
        except ValidationError as error:
            case["errors"] = [
                [list(issue["loc"]), issue["type"], issue["msg"]]
                for issue in error.errors(include_url=False)
            ]
        else:
            case["ops"] = Pass(
                add=list(ops.add_goals),
                close=[(close.id, close.status) for close in ops.close_goals],
                focus=ops.focus,
                advice=None if ops.advice is None else list(ops.advice),
            ).json()["ops"]
        cases.append(case)
    return cases


# ---------------------------------------------------------------- memory

Pieces = list[tuple[str, int]] | None


def _joined(pieces: Pieces) -> str | None:
    return None if pieces is None else "".join(text * times for text, times in pieces)


def _pieces_json(pieces: Pieces) -> list[list[object]] | None:
    return None if pieces is None else [[text, times] for text, times in pieces]


INTERVIEW = "Hold a 15-minute job interview in English"
RESTAURANT = "Order food in a restaurant"
SUMMARY = "Hablaste de una entrevista de trabajo y contaste tu experiencia en ventas."
TEST_GOALS = [
    (INTERVIEW, "active"),
    ("Learn phrasal verbs", "done"),
    ("Read a novel in English", "dropped"),
    (RESTAURANT, "active"),
]
TEST_COUNTS = [("past-simple-irregular", "Irregular past simple", 4), ("articles", "Articles", 3)]
FOCUS: Pieces = [(SPEC_FOCUS, 1)]

# (name, goals or None for no progress, focus, counts, summary)
MEMORY: list[
    tuple[str, list[tuple[str, str]] | None, Pieces, list[tuple[str, str, int]], Pieces]
] = [
    ("nothing", None, None, [], None),
    ("an empty progress", [], None, [], None),
    ("empty strings", [], [("", 1)], [], [("", 1)]),
    ("the test's lines", TEST_GOALS, FOCUS, TEST_COUNTS, [(SUMMARY, 1)]),
    ("the test's, a summary of 3000", TEST_GOALS, FOCUS, TEST_COUNTS, [(SUMMARY + " ", 40)]),
    ("the test's, 3000 x", TEST_GOALS, FOCUS, TEST_COUNTS, [("x", 3000)]),
    ("a summary alone", None, None, [], [(SUMMARY, 1)]),
    ("a focus alone", [], FOCUS, [], None),
    ("counts alone", None, None, TEST_COUNTS, None),
    ("goals alone", [(INTERVIEW, "active")], None, [], None),
    (
        "seven goals and six counts",
        [(f"Goal {n}", "active") for n in range(1, 8)],
        None,
        [(f"key-{n}", f"Mistake {n}", 10 - n) for n in range(1, 7)],
        None,
    ),
    (
        "closed goals skipped",
        [("Learn phrasal verbs", "done"), (INTERVIEW, "active")],
        FOCUS,
        [],
        None,
    ),
    ("closed goals only", [("a", "done"), ("b", "dropped")], None, [], [("   \n ", 1)]),
    (
        "one session in the singular",
        None,
        None,
        [("articles", "Articles", 2), ("w", "Word order", 1)],
        None,
    ),
    ("no session", None, None, [("articles", "Articles", 0)], None),
    ("a focus of white space", [], [(" \t\n\x1c\x1d\x1e\x1f\x85\xa0\u3000\u2028", 1)], [], None),
    ("a focus inside Python's white space", [], [("\u3000\x1f Focus \u2029\x0b", 1)], [], None),
    ("a focus after a zero-width space", [], [("\u200bFocus\ufeff", 1)], [], None),
    ("a focus over two lines", [], [("Two\nlines", 1)], [], None),
    ("a summary inside Python's white space", None, None, [], [("\x85\x1cHablaste\x1f\u2028 ", 1)]),
    ("a summary with CRLF", None, None, [], [("Line one\r\nline two\r\n", 1)]),
    ("a summary of 3000 accented", TEST_GOALS, FOCUS, TEST_COUNTS, [("é", 3000)]),
    ("a summary of 2000 emoji", TEST_GOALS, FOCUS, TEST_COUNTS, [("😀", 2000)]),
    ("goal titles of 200 emoji", [("😀" * 200, "active")] * 5, None, [], [(SUMMARY, 1)]),
    (
        "goal titles of 200 accented and a focus",
        [("ñ" * 200, "active")] * 5,
        [("f", 2000)],
        TEST_COUNTS,
        [(SUMMARY, 1)],
    ),
    ("labels past ASCII", None, None, [("k", "Pretérito indefinido 😀", 5)], None),
]


def _focus_leaving(room: int) -> Pieces:
    """A focus long enough that `room` characters are left for the summary itself."""
    used = len(memory_block(ProgressData(focus="x"), [], None)) - 1
    return [("x", MEMORY_MAX_CHARS - used - 1 - len("- Last session: ") - room)]


for room in [-2, -1, 0, 1, 2, 3, 10]:
    MEMORY.append(
        (f"room for {room}", [], _focus_leaving(room), [], [("Hablaste de tu trabajo.", 1)])
    )
MEMORY += [
    (
        "a cut that ends in spaces",
        [],
        _focus_leaving(30),
        [],
        [("a" * 20 + " " * 20 + "b" * 20, 1)],
    ),
    (
        "a cut that ends in ideographic spaces",
        [],
        _focus_leaving(30),
        [],
        [("a" * 20 + "\u3000" * 20 + "b" * 20, 1)],
    ),
    ("a cut that leaves only spaces", [], _focus_leaving(5), [], [("    xxxxxxxx", 1)]),
    ("a summary that just fits", [], _focus_leaving(23), [], [("Hablaste de tu trabajo.", 1)]),
    ("a summary one too long", [], _focus_leaving(22), [], [("Hablaste de tu trabajo.", 1)]),
    ("a cut through emoji", [], _focus_leaving(12), [], [("😀", 40)]),
]


def record_memory() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    for name, goals, focus, counts, summary in MEMORY:
        progress = (
            None
            if goals is None
            else ProgressData.model_validate(
                {
                    "goals": [{"title": title, "status": status} for title, status in goals],
                    "focus": _joined(focus),
                }
            )
        )
        key_counts = [
            KeyCount(key=key, label=label, sessions=sessions, examples=())
            for key, label, sessions in counts
        ]
        block = memory_block(progress, key_counts, _joined(summary))
        assert len(block) <= MEMORY_MAX_CHARS, name
        cases.append(
            {
                "name": name,
                "progress": None
                if goals is None
                else {"goals": [list(goal) for goal in goals], "focus": _pieces_json(focus)},
                "counts": [list(count) for count in counts],
                "summary": _pieces_json(summary),
                "block": block,
            }
        )
    return cases


# ---------------------------------------------------------------- the file


def _escaped(char: str) -> str:
    """A character as a JSON escape, past U+FFFF as a surrogate pair."""
    code = ord(char)
    if code <= 0xFFFF:
        return f"\\u{code:04x}"
    code -= 0x10000
    return f"\\u{0xD800 + (code >> 10):04x}\\u{0xDC00 + (code & 0x3FF):04x}"


def _line(item: object) -> str:
    """One JSON line: printable characters past ASCII as they are, the others escaped, so that
    no raw line break or space-like character reaches the file."""
    return "".join(
        char if char.isprintable() else _escaped(char)
        for char in json.dumps(item, separators=(",", ":"), ensure_ascii=False)
    )


def _block(items: list[Any]) -> str:
    return "[\n" + ",\n".join(_line(item) for item in items) + "\n]"


def main() -> None:
    assert yaml.__version__ == "6.0.3", yaml.__version__
    assert yaml.__with_libyaml__
    assert pydantic.VERSION == "2.14.1", pydantic.VERSION
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    golden: dict[str, Any] = {
        "versions": {
            "pyyaml": yaml.__version__,
            "pydantic": pydantic.VERSION,
            "python": ".".join(str(part) for part in sys.version_info[:3]),
        },
        "constants": {
            "progress_body": PROGRESS_BODY,
            "goal_title_max": GOAL_TITLE_MAX,
            "memory_max_chars": MEMORY_MAX_CHARS,
        },
        "scenarios": [{"name": name, **given.json()} for name, given in SCENARIOS],
        "files": record_files(),
        "apply": record_apply(),
        "ops": record_ops(),
        "memory": record_memory(),
    }
    for section in ("scenarios", "files", "apply", "ops", "memory"):
        names = [case["name"] for case in golden[section]]
        assert len(names) == len(set(names)), section
    parts = [
        f'"versions": {_line(golden["versions"])}',
        f'"constants": {_line(golden["constants"])}',
    ]
    parts += [f"{json.dumps(name)}: {_block(golden[name])}" for name in list(golden)[2:]]
    text = "{\n" + ",\n".join(parts) + "\n}\n"
    assert json.loads(text) == golden
    size = len(text.encode("utf-8"))
    assert size < 1000 * 1024, f"progress.json would be {size} bytes"
    OUTPUT.write_text(text, encoding="utf-8")
    print(
        f"{OUTPUT.name}: {size} bytes",
        {name: len(golden[name]) for name in list(golden)[2:]},
    )


if __name__ == "__main__":
    main()
