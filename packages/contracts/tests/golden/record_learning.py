"""Record `learning.json`: how the Python api reads the learning folder's request bodies, for
`packages/contracts/tests/learning_validation.rs`.

Run from the repository root, then commit both files:

    uv run python packages/contracts/tests/golden/record_learning.py

The bodies are those of `PUT /v1/notebook` (`NotebookSettings`), `POST /v1/notebook/requests`
(`MaterialRequest`), `PUT /v1/library/file` (`FileWrite`), `POST /v1/library/folders`
(`NewFolder`), `POST /v1/library/check` (`CheckRequest`) and `POST /v1/library/move`
(`MoveRequest`). Each is validated as `record_validation.py` describes: FastAPI's
`TypeAdapter(Model).validate_python(json.loads(raw), from_attributes=True)`, Python (lax) mode.

The golden has three parts. The first two are a list of cases per body:

- `bodies`: `{"name", "input"}` plus either `"ok"`, the body as `model_dump(mode="json")`, or
  `"errors"`, the issues (`loc` relative to the body, `msg`, `type`) in pydantic's order: the
  fields in the model's order, then the extra keys in the body's order.
- `lone_surrogates`: bodies holding a lone surrogate (`"\\ud800"`), which `json.loads` keeps in a
  `str` and a Rust `String` cannot hold. `"surrogates"` lists where the body held one, and
  `"input"` is the body as `vt-api`'s `http/body.rs` hands it to the Rust validators: `{}` at each
  of those places. The api renames a refusal at one of them `string_unicode`, but for an extra
  field. Every case is refused.

  A plain `str` takes a lone surrogate (`FileWrite.version`): pydantic accepts the body. The
  route answers 422 `string_unicode` there, as ruled for milestone 3, so no case holds one in
  `version`; `record_surrogates` checks that each case's answer is the api's.

The third, `stripped`, gives the code points each strip removes from the ends of a string, as
`[first, last]` ranges, found by trying every code point but the surrogates: `folder`, Python's
`str.strip()` through `_blank_is_none`, and `text`, pydantic-core's `strip_whitespace`.

A string longer than `INLINE_MAX` characters is written as `{"$parts": [[piece, count], ...]}`:
each piece repeated `count` times, joined. No input holds a `$parts` key of its own.
"""

import json
import sys
from pathlib import Path
from typing import Any

from pydantic import BaseModel, TypeAdapter, ValidationError

from vt_contracts.library import (
    FILE_TEXT_MAX,
    LIBRARY_PATH_MAX,
    CheckRequest,
    FileWrite,
    MoveRequest,
    NewFolder,
)
from vt_contracts.notebook import MaterialRequest, NotebookSettings

OUTPUT = Path(__file__).with_name("learning.json")

INLINE_MAX = 1000
"""Strings longer than this (in characters) are kept as `$parts`."""
PARTS = "$parts"

FOLDER_MAX = 1024
REQUEST_MAX = 500

S = "\ud800"
"""A lone high surrogate, as `json.loads` reads the escape `"\\ud800"`."""
T = "\udc00"
"""A lone low surrogate."""

type Case = tuple[str, Any]
"""A case's name and its input (any JSON value)."""

NOT_OBJECTS: list[Case] = [
    ("a JSON array instead of an object", [1, 2]),
    ("an empty JSON array", []),
    ("a JSON string instead of an object", "/home/learner/notes"),
    ("an empty JSON string instead of an object", ""),
    ("JSON null instead of an object", None),
    ("a JSON number instead of an object", 42),
    ("a JSON float instead of an object", 1.5),
    ("JSON true instead of an object", True),
    ("JSON false instead of an object", False),
    ("an array holding the body", [{"path": "a.md"}]),
    ("an array of key-value pairs", [["path", "a.md"]]),
    ("a JSON-encoded object (a string)", '{"path": "a.md"}'),
    ("a JSON string of spaces", "   "),
    ("an array holding an empty array", [[]]),
]

NOT_STRINGS: list[Case] = [
    # pydantic's `str` takes no number or boolean in lax mode: never "5" or "True".
    ("an integer", 5),
    ("zero", 0),
    ("a negative integer", -1),
    ("a float", 1.5),
    ("a float with no fraction", 2.0),
    ("the largest u64", 18446744073709551615),
    ("true", True),
    ("false", False),
    ("a list of a string", ["a.md"]),
    ("an empty list", []),
    ("an object", {"path": "a.md"}),
    ("an empty object", {}),
]

# ---------------------------------------------------------------- white space

LOOK_ALIKES: list[tuple[str, str]] = [
    # Neither strip removes these: they are not white space in Unicode 16.
    ("a zero-width space", "\u200b"),
    ("a byte-order mark", "\ufeff"),
    ("a Mongolian vowel separator", "\u180e"),
    ("a word joiner", "\u2060"),
    ("a soft hyphen", "\u00ad"),
    ("a NUL", "\x00"),
    ("an escape", "\x1b"),
    ("a delete", "\x7f"),
    ("a Braille blank", "\u2800"),
    ("a Hangul filler", "\u3164"),
]


def _stripped_by(field_strip: Any) -> list[int]:
    """The code points `field_strip` removes from the ends of `<c>x`, found by trying each one."""
    return [
        point
        for point in range(sys.maxunicode + 1)
        if not 0xD800 <= point <= 0xDFFF and field_strip(chr(point) + "x") == "x"
    ]


SETTINGS = TypeAdapter(NotebookSettings)
REQUEST = TypeAdapter(MaterialRequest)

FOLDER_STRIPS = _stripped_by(
    lambda text: SETTINGS.validate_python({"folder": text}, from_attributes=True).folder
)
"""Python's `str.strip()`, through `_blank_is_none`."""
TEXT_STRIPS = _stripped_by(
    lambda text: REQUEST.validate_python({"text": text}, from_attributes=True).text
)
"""pydantic-core's `strip_whitespace`."""
SPACES = sorted(set(FOLDER_STRIPS) | set(TEXT_STRIPS))
"""Every code point either strip removes."""


def _ranges(points: list[int]) -> list[list[int]]:
    """Sorted code points as `[first, last]` ranges."""
    ranges: list[list[int]] = []
    for point in points:
        if ranges and ranges[-1][1] == point - 1:
            ranges[-1][1] = point
        else:
            ranges.append([point, point])
    return ranges


def _space_cases(make: Any) -> list[Case]:
    """For every code point either strip removes, and for each look-alike: the character alone,
    and around a word."""
    cases: list[Case] = []
    for point in SPACES:
        char = chr(point)
        cases.append((f"U+{point:04X} alone", make(char)))
        cases.append((f"U+{point:04X} around a word", make(f"{char}a b{char}")))
    for name, char in LOOK_ALIKES:
        cases.append((f"{name} alone (U+{ord(char):04X})", make(char)))
        cases.append((f"{name} around a word (U+{ord(char):04X})", make(f"{char}a b{char}")))
    return cases


# ---------------------------------------------------------------- notebook settings

FLAGS: list[Case] = [
    ("true", True),
    ("false", False),
    ("the string true", "true"),
    ("the string TRUE", "TRUE"),
    ("the string On", "On"),
    ("the string off", "off"),
    ("the string yes", "yes"),
    ("the string NO", "NO"),
    ("the string t", "t"),
    ("the string f", "f"),
    ("the string y", "y"),
    ("the string n", "n"),
    ("the string 1", "1"),
    ("the string 0", "0"),
    ("the integer 1", 1),
    ("the integer 0", 0),
    ("the float 1.0", 1.0),
    ("the float 0.0", 0.0),
    ("the float -0.0", -0.0),
    ("the integer 2", 2),
    ("the integer -1", -1),
    ("the float 0.5", 0.5),
    ("the float 2.0", 2.0),
    ("the float 9.3e18 (past i64)", 9.3e18),
    ("the largest i64", 9223372036854775807),
    ("one past the largest i64", 9223372036854775808),
    ("the largest u64", 18446744073709551615),
    ("the string maybe", "maybe"),
    ("the string 1.0", "1.0"),
    ("an empty string", ""),
    ("a padded string", " true"),
    ("a dotless i", "\u0131"),
    ("null (not optional)", None),
    ("a list", [True]),
    ("an object", {"value": True}),
]


def notebook_settings() -> list[Case]:
    def folder(value: Any) -> dict[str, Any]:
        return {"folder": value}

    longest = "/" + "a" * (FOLDER_MAX - 1)
    folders: list[Case] = [
        # Blank is None: Python's `str.strip()`, then `or None`.
        ("null", None),
        ("empty", ""),
        ("spaces", "   "),
        ("a tab", "\t"),
        ("a newline between spaces", " \n "),
        ("CR LF", "\r\n"),
        ("the information separators U+001C to U+001F (str.strip)", "\x1c\x1d\x1e\x1f"),
        ("an ideographic space", "\u3000"),
        ("a next line, a line and a paragraph separator", "\x85\u2028\u2029"),
        ("2000 spaces (blank before any bound)", " " * 2000),
        ("2000 ideographic spaces", "\u3000" * 2000),
        # Stripped at the ends only.
        ("an absolute path", "/srv/notes"),
        ("a path inside spaces", "  /a  "),
        ("inner spaces are kept", " /home/learner/My notes "),
        ("inside information separators (str.strip)", "\x1c/a\x1f"),
        ("inside a no-break and an ideographic space", "\u00a0/a\u3000"),
        ("a Windows path", "C:\\Users\\learner\\notes"),
        ("a relative path (not checked here)", "notes"),
        ("a NUL inside", "/a\x00b"),
        ("a non-ASCII path", "/home/josé/apuntes-de-inglés"),
        # At most 1024 characters, counted after stripping, in code points.
        ("1024 characters", longest),
        ("1025 characters", longest + "a"),
        ("1024 characters inside spaces", "  " + longest + "  "),
        ("1024 characters inside information separators", "\x1c" + longest + "\x1f"),
        ("1025 characters inside spaces", "  " + longest + "a  "),
        ("1024 ñ", "ñ" * 1024),
        ("1025 ñ", "ñ" * 1025),
        ("1024 ñ inside spaces", " " + "ñ" * 1024 + "\n"),
        ("1025 ñ inside ideographic spaces", "\u3000" + "ñ" * 1025 + "\u3000"),
        ("1024 é (2 UTF-8 bytes each)", "/" + "é" * 1023),
        ("1025 é", "/" + "é" * 1024),
        ("1024 emoji (code points, not UTF-16 units)", "\U0001f600" * 1024),
        ("1025 emoji", "\U0001f600" * 1025),
        ("1024 code points of n and a combining tilde", "n\u0303" * 512),
        ("1026 code points of n and a combining tilde", "n\u0303" * 513),
        ("1024 CJK characters (3 UTF-8 bytes each)", "\u4f8b" * 1024),
        ("1025 CJK characters", "\u4f8b" * 1025),
        # Only a string is stripped: a list of a blank or long string is not a string.
        ("a list of a blank string (not blank)", ["  "]),
        ("a list of 1025 characters (not too long)", ["x" * 1025]),
        ("an object of a blank string", {"": "  "}),
        # Never coerced to a path such as "5" or "True".
        *NOT_STRINGS,
    ]
    return [
        ("valid: an empty object (the environment's folder, off)", {}),
        ("valid: a folder and automatic material", {"folder": "/srv/notes", "auto_material": True}),
        ("valid: null folder, automatic material", {"folder": None, "auto_material": True}),
        ("valid: the Python test's JSON body", {"folder": " /srv/notes ", "auto_material": True}),
        ("valid: keys in another order", {"auto_material": False, "folder": "/a"}),
        *[(f"folder: {name}", folder(value)) for name, value in folders],
        *[(f"folder: {name}", folder(value)) for name, value in _space_cases(lambda c: c)],
        *[(f"auto_material: {name}", {"auto_material": value}) for name, value in FLAGS],
        (
            "auto_material: a blank folder and the string yes",
            {"folder": "  ", "auto_material": "yes"},
        ),
        ("an extra field", {"folder": "/a", "auto_material": False, "extra": 1}),
        ("a misspelt folder", {"Folder": "/a"}),
        ("a camel-case auto_material", {"folder": "/a", "autoMaterial": True}),
        ("a hyphenated auto_material", {"auto-material": True}),
        ("two extra fields, reported in input order", {"zz": 1, "folder": "/a", "aa": 2}),
        (
            "the view sent back (its read-only fields are refused)",
            {
                "folder": "/srv/notes",
                "folder_source": "saved",
                "auto_material": True,
                "pending_notes": 0,
                "pending_requests": 0,
                "failed_requests": [],
                "last_error": None,
                "state_rebuilt": False,
            },
        ),
        (
            "several at once",
            {"zz": 1, "folder": 5, "auto_material": "maybe", "aa": None},
        ),
        (
            "several at once: a long folder and a null flag",
            {"auto_material": None, "folder": "x" * 1025, "extra": "x"},
        ),
        (
            "several at once: keys in reverse order (the model's order wins)",
            {"aa": 1, "auto_material": "maybe", "folder": 5, "zz": 2},
        ),
        ("a blank folder and a wrong flag", {"folder": "   ", "auto_material": "maybe"}),
        ("a folder of separators and a wrong flag", {"folder": "\x1c\x1f", "auto_material": 2}),
        ("a long folder and a valid flag", {"folder": "x" * 1025, "auto_material": True}),
        (
            "a long folder inside spaces and a wrong flag",
            {"folder": " " + "x" * 1025, "auto_material": ""},
        ),
        ("a list for both", {"folder": [], "auto_material": []}),
        ("a folder that is not a string and a valid flag", {"folder": 1, "auto_material": "on"}),
        ("an empty key", {"": "/a"}),
        ("a key with a trailing space", {"folder ": "/a"}),
        ("a key in upper case beside the field", {"FOLDER": "/a", "folder": "/b"}),
        ("the body wrapped in an object", {"settings": {"folder": "/a"}}),
        *NOT_OBJECTS,
    ]


# ---------------------------------------------------------------- material requests


def material_request() -> list[Case]:
    def text(value: Any) -> dict[str, Any]:
        return {"text": value}

    texts: list[Case] = [
        ("a request", "Exercises on phrasal verbs"),
        ("stripped", "  x "),
        ("the learner's words inside are kept", "  Ejercicios de phrasal verbs\n  con 'get'  "),
        ("500 characters", "x" * 500),
        ("500 characters inside spaces and a newline", "  " + "x" * 500 + "\n"),
        ("501 characters", "x" * 501),
        ("501 characters inside spaces", " " + "x" * 501 + " "),
        ("500 ñ", "ñ" * 500),
        ("501 ñ", "ñ" * 501),
        ("500 emoji (code points, not UTF-16 units)", "\U0001f600" * 500),
        ("501 emoji", "\U0001f600" * 501),
        ("500 code points of n and a combining tilde", "n\u0303" * 250),
        ("502 code points of n and a combining tilde", "n\u0303" * 251),
        ("empty (the singular message)", ""),
        ("spaces only", "   "),
        ("a newline and a tab between spaces", " \n\t "),
        ("2000 spaces (too short, not too long)", " " * 2000),
        ("an information separator is kept (pydantic-core's strip)", "\x1c"),
        ("the four information separators are kept", "\x1c\x1d\x1e\x1f"),
        ("inside information separators, kept", "\x1cx\x1f"),
        ("an information separator and 499 characters", "\x1c" + "x" * 499),
        ("an information separator and 500 characters", "\x1c" + "x" * 500),
        ("inside ideographic spaces", "\u3000guide\u3000"),
        ("a zero-width space is kept", "\u200bguide"),
        ("null (not optional)", None),
        ("a list of a blank string (not too short)", ["  "]),
        ("a list of 501 characters (not too long)", ["x" * 501]),
        *NOT_STRINGS,
    ]
    return [
        ("valid: the Python test's JSON body", {"text": " A guide to the past simple "}),
        *[(f"text: {name}", text(value)) for name, value in texts],
        *[(f"text: {name}", text(value)) for name, value in _space_cases(lambda c: c)],
        ("an empty object", {}),
        ("an extra field", {"text": "Exercises on phrasal verbs", "extra": 1}),
        ("a misspelt text", {"Text": "x"}),
        ("a kind besides the text", {"text": "x", "kind": "guide"}),
        ("two extra fields, reported in input order", {"zz": 1, "text": "x", "aa": 2}),
        ("several at once", {"zz": 1, "text": "   ", "aa": 2}),
        ("several at once: missing text", {"request": "x", "kind": "guide"}),
        ("several at once: a long text after the extras", {"zz": 1, "aa": 2, "text": "x" * 501}),
        ("the body wrapped in an object", {"body": {"text": "x"}}),
        *NOT_OBJECTS,
    ]


# ---------------------------------------------------------------- library bodies


def _path_cases() -> list[Case]:
    """A `_LibraryPath`: 1 to 1024 characters, counted in code points, never stripped."""
    longest = "a" * (LIBRARY_PATH_MAX - 3) + ".md"
    return [
        ("a note", "notes/a.md"),
        ("one character", "a"),
        ("a space (not stripped)", " "),
        ("surrounding spaces are kept", "  notes/a.md  "),
        ("an information separator is kept", "\x1c"),
        ("an ideographic space is kept", "\u3000"),
        ("a NUL", "\x00"),
        ("dot segments (not checked here)", "../../etc/passwd"),
        ("a Windows path (not checked here)", "C:\\Users\\a.md"),
        ("the Python test's note name", "notes/Guía #2 100%?.md"),
        ("1024 characters", longest),
        ("1025 characters", longest + "x"),
        ("1024 ñ", "ñ" * 1024),
        ("1025 ñ", "ñ" * 1025),
        ("1024 emoji (code points, not UTF-16 units)", "\U0001f600" * 1024),
        ("1025 emoji", "\U0001f600" * 1025),
        ("1024 code points of n and a combining tilde", "n\u0303" * 512),
        ("1026 code points of n and a combining tilde", "n\u0303" * 513),
        ("1025 spaces (not stripped)", " " * 1025),
        ("empty (the singular message)", ""),
        ("null", None),
        *NOT_STRINGS,
    ]


def file_write() -> list[Case]:
    valid = {"path": "notes/a.md", "text": "Hello", "version": "5-7"}
    texts: list[Case] = [
        ("empty (a new note)", ""),
        ("surrounding spaces are kept", "  Hello  "),
        ("line breaks of every kind are kept", "a\r\nb\rc\x85d\u2028e\x0b"),
        ("a NUL", "\x00"),
        ("a million characters", "a" * FILE_TEXT_MAX),
        ("a million é (two UTF-8 bytes each)", "é" * FILE_TEXT_MAX),
        ("a million emoji (code points, not UTF-16 units)", "\U0001f600" * FILE_TEXT_MAX),
        ("a million and one characters", "a" * (FILE_TEXT_MAX + 1)),
        ("a million and one é", "é" * (FILE_TEXT_MAX + 1)),
        ("a million and one emoji", "\U0001f600" * (FILE_TEXT_MAX + 1)),
        ("a million spaces and one (not stripped)", " " * (FILE_TEXT_MAX + 1)),
        ("null", None),
        *NOT_STRINGS,
    ]
    versions: list[Case] = [
        ("null (create only if absent)", None),
        ("empty (no bound)", ""),
        ("a version", "1764700000000000000-42"),
        ("surrounding spaces are kept", " 5-7 "),
        ("2000 characters (no bound)", "v" * 2000),
        ("blank", "   "),
        *NOT_STRINGS,
    ]
    return [
        ("valid", valid),
        ("valid: a new note", {"path": "notes/new.md", "text": "", "version": None}),
        ("valid: keys in another order", {"version": None, "text": "x", "path": "a.md"}),
        *[(f"path: {name}", {**valid, "path": value}) for name, value in _path_cases()],
        *[(f"text: {name}", {**valid, "text": value}) for name, value in texts],
        *[(f"version: {name}", {**valid, "version": value}) for name, value in versions],
        ("an empty object", {}),
        ("missing version (it must be sent, even null)", {"path": "notes/a.md", "text": "x"}),
        ("missing path", {"text": "x", "version": None}),
        ("missing text", {"path": "a.md", "version": None}),
        ("an extra field", {**valid, "extra": 1}),
        (
            "a misspelt version",
            {"path": "notes/a.md", "text": "x", "base_version": "5-7"},
        ),
        ("the file sent back", {**valid, "title": "A", "kind": "note", "checking": False}),
        ("two extra fields, reported in input order", {"zz": 1, **valid, "aa": 2}),
        (
            "several at once",
            {"zz": 1, "path": "", "text": "a" * (FILE_TEXT_MAX + 1), "version": 5, "aa": 2},
        ),
        ("several at once: nulls and a missing version", {"path": None, "text": None}),
        (
            "several at once: keys in reverse order (the model's order wins)",
            {"aa": 1, "version": 5, "text": None, "path": "", "zz": 2},
        ),
        (
            "several at once: missing fields around a wrong one",
            {"zz": 1, "version": 5},
        ),
        ("missing path and text, an extra field first", {"extra": 1, "version": None}),
        ("the body wrapped in an object", {"file": valid}),
        *NOT_OBJECTS,
    ]


def _one_path(field: str = "path") -> list[Case]:
    valid = {field: "notes"}
    return [
        ("valid", valid),
        *[(f"{field}: {name}", {field: value}) for name, value in _path_cases()],
        ("an empty object", {}),
        ("an extra field", {**valid, "extra": 1}),
        ("a misspelt path", {"Path": "notes"}),
        ("a list of paths", {"paths": ["notes"]}),
        ("two extra fields, reported in input order", {"zz": 1, **valid, "aa": 2}),
        ("several at once", {"zz": 1, field: "", "aa": 2}),
        ("several at once: missing path", {"zz": 1, "aa": 2}),
        ("the body wrapped in an object", {"body": valid}),
        *NOT_OBJECTS,
    ]


def move_request() -> list[Case]:
    valid = {"source": "notes/a.md", "target": "notes/b.md"}
    return [
        ("valid", valid),
        ("valid: keys in another order", {"target": "notes/b.md", "source": "notes/a.md"}),
        ("valid: the same path twice (not checked here)", {"source": "a.md", "target": "a.md"}),
        *[(f"source: {name}", {**valid, "source": value}) for name, value in _path_cases()],
        *[(f"target: {name}", {**valid, "target": value}) for name, value in _path_cases()],
        ("an empty object", {}),
        ("missing target", {"source": "notes/a.md"}),
        ("missing source", {"target": "notes/b.md"}),
        ("the spec's from and to", {"from": "notes/a.md", "to": "notes/b.md"}),
        ("an extra field", {**valid, "extra": 1}),
        ("two extra fields, reported in input order", {"zz": 1, **valid, "aa": 2}),
        ("several at once", {"zz": 1, "target": "x" * 1025, "source": "", "aa": 2}),
        ("several at once: not strings", {"source": 5, "target": None, "extra": 1}),
        ("several at once: target first", {"target": "", "source": 5}),
        ("several at once: a missing source after a wrong target", {"target": [], "zz": 1}),
        ("the body wrapped in an object", {"move": valid}),
        *NOT_OBJECTS,
    ]


BODIES: dict[str, tuple[type[BaseModel], list[Case]]] = {
    "NotebookSettings": (NotebookSettings, notebook_settings()),
    "MaterialRequest": (MaterialRequest, material_request()),
    "FileWrite": (FileWrite, file_write()),
    "NewFolder": (NewFolder, _one_path()),
    "CheckRequest": (CheckRequest, _one_path()),
    "MoveRequest": (MoveRequest, move_request()),
}

# ---------------------------------------------------------------- lone surrogates

SURROGATES: dict[str, list[Case]] = {
    "NotebookSettings": [
        ("in the folder", {"folder": S}),
        ("in a folder inside spaces", {"folder": "  " + S + "  "}),
        ("in a folder of 1025 (unicode, not the length)", {"folder": S * 1025}),
        ("a low one in a path", {"folder": "/a" + T}),
        ("in a list for the folder", {"folder": [S]}),
        ("in the flag", {"auto_material": S}),
        ("in a field that does not exist", {"folder": "/a", "extra": S}),
        ("in every field", {"folder": S, "auto_material": S, "extra": S}),
        ("in the folder, with a wrong flag", {"folder": S, "auto_material": "maybe"}),
    ],
    "MaterialRequest": [
        ("in the text", {"text": S}),
        ("in a text inside spaces", {"text": "  " + S + "  "}),
        ("in a text of 501 (unicode, not the length)", {"text": S * 501}),
        ("in a list for the text", {"text": [S]}),
        ("in a field that does not exist", {"x": S}),
    ],
    "FileWrite": [
        ("in the path", {"path": S, "text": "", "version": None}),
        ("in the text", {"path": "a.md", "text": "a" + S, "version": None}),
        ("in the path and the text", {"path": S, "text": T, "version": None}),
        ("in the path, with wrong text and version", {"path": S, "text": 5, "version": 5}),
        ("in the text, with an empty path", {"path": "", "text": S, "version": None}),
        (
            "in a path of 1025 (unicode, not the length)",
            {"path": S * 1025, "text": "", "version": None},
        ),
        ("in a field that does not exist", {"path": "a.md", "text": "", "version": None, "x": S}),
    ],
    "NewFolder": [
        ("in the path", {"path": S}),
        ("in a path of 1025", {"path": S * 1025}),
        ("in a field that does not exist", {"path": "a", "x": S}),
    ],
    "CheckRequest": [
        ("in the path", {"path": "exercises/" + S + ".md"}),
        ("in a list for the path", {"path": [S]}),
    ],
    "MoveRequest": [
        ("in the source", {"source": S, "target": "b.md"}),
        ("in the target", {"source": "a.md", "target": T}),
        ("in both", {"source": S, "target": S}),
        ("in the source, with an empty target", {"source": S, "target": ""}),
        (
            "in the target, with an empty source and an extra field",
            {"source": "", "target": S, "x": 1},
        ),
    ],
}


# ---------------------------------------------------------------- recording


def _parts(text: str) -> list[list[Any]]:
    """`text` as `[piece, count]` runs: a piece of 1 to 8 characters repeated, when the run
    covers at least 8 characters; other characters gathered as pieces of count 1."""
    parts: list[list[Any]] = []
    loose: list[str] = []
    at = 0
    while at < len(text):
        best = (1, 1)
        for period in range(1, 9):
            unit = text[at : at + period]
            if len(unit) < period:
                break
            count = 1
            while text.startswith(unit, at + count * period):
                count += 1
            if count >= 2 and period * count > best[0] * best[1]:
                best = (period, count)
        period, count = best
        if period * count >= 8:
            if loose:
                parts.append(["".join(loose), 1])
                loose = []
            parts.append([text[at : at + period], count])
            at += period * count
        else:
            loose.append(text[at])
            at += 1
    if loose:
        parts.append(["".join(loose), 1])
    assert "".join(piece * count for piece, count in parts) == text
    return parts


def _compacted(value: Any) -> Any:
    """`value` with every string longer than `INLINE_MAX` as `{"$parts": ...}`."""
    if isinstance(value, str):
        return {PARTS: _parts(value)} if len(value) > INLINE_MAX else value
    if isinstance(value, list):
        return [_compacted(item) for item in value]
    if isinstance(value, dict):
        assert PARTS not in value, f"an input holds a {PARTS} key"
        return {key: _compacted(item) for key, item in value.items()}
    return value


def _check_readable(value: Any, where: str) -> None:
    """`serde_json` (without arbitrary precision) reads an integer past 64 bits as a float, and
    reads no NaN or infinity: such an input would not reach the Rust validator as Python saw
    it."""
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return
    if isinstance(value, int):
        assert -(2**63) <= value < 2**64, f"{where}: {value} does not fit 64 bits"
    elif isinstance(value, float):
        assert value == value, f"{where}: {value} is NaN"
        assert abs(value) != float("inf"), f"{where}: {value} is infinite"
    elif isinstance(value, list):
        for item in value:
            _check_readable(item, where)
    else:
        for item in value.values():
            _check_readable(item, where)


def _validate(model: type[BaseModel], body: Any) -> tuple[str, Any]:
    try:
        validated = TypeAdapter(model).validate_python(body, from_attributes=True)
    except ValidationError as error:
        return "errors", [
            {"loc": list(issue["loc"]), "msg": issue["msg"], "type": issue["type"]}
            for issue in error.errors(include_url=False)
        ]
    return "ok", validated.model_dump(mode="json")


def record_body(model: type[BaseModel], name: str, value: Any) -> dict[str, Any]:
    # A round trip through JSON text: the api reads `json.loads` of the request.
    body = json.loads(json.dumps(value))
    _check_readable(body, name)
    outcome, result = _validate(model, body)
    return {"name": name, "input": _compacted(body), outcome: _compacted(result)}


def _has_surrogate(text: str) -> bool:
    return any(0xD800 <= ord(char) <= 0xDFFF for char in text)


def _surrogate_places(value: Any, loc: list[Any]) -> list[list[Any]]:
    if isinstance(value, str):
        return [loc] if _has_surrogate(value) else []
    if isinstance(value, list):
        return [
            p for index, item in enumerate(value) for p in _surrogate_places(item, [*loc, index])
        ]
    if isinstance(value, dict):
        return [p for key, item in value.items() for p in _surrogate_places(item, [*loc, key])]
    return []


def _handed_over(value: Any, loc: list[Any], places: list[list[Any]]) -> Any:
    """The body as the validators get it: `{}` at each place holding a lone surrogate."""
    if isinstance(value, str):
        return {} if loc in places else value
    if isinstance(value, list):
        return [_handed_over(item, [*loc, index], places) for index, item in enumerate(value)]
    if isinstance(value, dict):
        return {key: _handed_over(item, [*loc, key], places) for key, item in value.items()}
    return value


def record_surrogates(model: type[BaseModel], name: str, value: Any) -> dict[str, Any]:
    # `json.dumps` writes a lone surrogate as its escape, and `json.loads` reads it back.
    body = json.loads(json.dumps(value))
    places = _surrogate_places(body, [])
    assert places, f"{name}: no lone surrogate"
    outcome, result = _validate(model, body)
    assert outcome == "errors", f"{name}: pydantic accepts it, the api does not"
    refused = [issue["loc"] for issue in result]
    for place in places:
        # A field of the model holding one must be refused there, as the api refuses it.
        if len(place) == 1 and place[0] in model.model_fields:
            assert place in refused, f"{name}: pydantic takes a lone surrogate at {place}"
    return {
        "name": name,
        "input": _compacted(_handed_over(body, [], places)),
        "surrogates": places,
        outcome: result,
    }


def _compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, allow_nan=False)


def _is_case(value: Any) -> bool:
    return isinstance(value, dict) and "name" in value


def _layout(value: Any, depth: int = 0) -> str:
    """The golden as JSON: objects spread over lines, but each case on one line of its own."""
    pad = "  " * depth
    if isinstance(value, dict) and value and not _is_case(value):
        members = [
            f"{pad}  {_compact(key)}: {_layout(item, depth + 1)}" for key, item in value.items()
        ]
        return "{\n" + ",\n".join(members) + f"\n{pad}}}"
    if isinstance(value, list) and value and all(_is_case(item) for item in value):
        cases = [f"{pad}  {_compact(item)}" for item in value]
        return "[\n" + ",\n".join(cases) + f"\n{pad}]"
    return _compact(value)


def _unique(names: list[str], where: str) -> None:
    duplicates = sorted({name for name in names if names.count(name) > 1})
    assert not duplicates, f"{where}: duplicate case names {duplicates}"


def main() -> None:
    bodies: dict[str, list[dict[str, Any]]] = {}
    for body, (model, cases) in BODIES.items():
        _unique([name for name, _ in cases], body)
        bodies[body] = [record_body(model, name, value) for name, value in cases]

    surrogates: dict[str, list[dict[str, Any]]] = {}
    for body, cases in SURROGATES.items():
        model = BODIES[body][0]
        _unique([name for name, _ in cases], f"{body} (lone surrogates)")
        surrogates[body] = [record_surrogates(model, name, value) for name, value in cases]

    golden = {
        "bodies": bodies,
        "lone_surrogates": surrogates,
        "stripped": {"folder": _ranges(FOLDER_STRIPS), "text": _ranges(TEXT_STRIPS)},
    }
    OUTPUT.write_text(_layout(golden) + "\n", encoding="utf-8")
    for part, recorded in (("bodies", bodies), ("lone_surrogates", surrogates)):
        for body, cases_out in recorded.items():
            refused = sum("errors" in case for case in cases_out)
            print(
                f"{part}.{body}: {len(cases_out)} cases "
                f"({len(cases_out) - refused} ok, {refused} refused)"
            )
    print("str.strip() removes:", " ".join(f"U+{point:04X}" for point in FOLDER_STRIPS))
    print("strip_whitespace removes:", " ".join(f"U+{point:04X}" for point in TEXT_STRIPS))


if __name__ == "__main__":
    main()
