"""Record `frontmatter.json`: what the Python api's `vt_api.domain.notebook.frontmatter` writes and
reads, for `services/api/tests/pyyaml_dump.rs` and `services/api/tests/frontmatter.rs`. That is
PyYAML 6.0.3's `SafeRepresenter`, `Serializer` and pure-Python `Emitter` (through the module's
`_PlainDumper`), and the module's own `split_front_matter`, `join_front_matter` and `set_keys`,
which read YAML through `_safe_load` (libyaml 0.2.5, then pure PyYAML).

Run from the repository root with the repository's virtual environment, then commit both files:

    .venv/bin/python -I services/api/tests/golden/record_frontmatter.py

The sections:
- `versions`: PyYAML's and Python's.
- `widths`: the widths every `dump` case is written at: 80 (the api's) and 1000.
- `narrow`: the widths of `other_widths`.
- `learner_keys`, `learner_values`: the Python test's learner keys and `_LEARNER_VALUES`.
- `dump`: `yaml.dump(value, Dumper=_PlainDumper, sort_keys=False, allow_unicode=True,
  width=width)`, which for a non-empty mapping at width 80 is `frontmatter._dump` (checked here).
  Each case has `name`, `value` and `dumped`: the text at 80, then at 1000 (`null` when it is the
  same). Its topics:
  - `types`: every type the api writes, at the root, as a mapping's value and as a list's item;
  - `strings`: awkward strings as a mapping's value and key; the awkward ones (not the escapes)
    also at the root, and when long or over several lines as a list's item and two levels down
    (`{"a": [{"b": s}]}`), where folding and continuation lines indent further;
  - `keys`: keys around the simple-key limit (`check_simple_key` counts the key's text and its
    prepared tag, `!!str`, `!!int` or `!!timestamp`, against 128, so a str key of 122 characters
    is simple and one of 123 is not), keys of every type, and keys over several lines;
  - `collections`: nested, empty and long collections, and one list written twice through two
    names (`ignore_aliases`: no `&id001`);
  - `tagged`: binary data (a `!!binary` literal block of `base64.encodebytes` lines), sets (a
    `!!set` mapping of each member to null) and `!!omap`/`!!pairs` (a list of two-item lists),
    empty ones included, at the root, as a value, as an item, three levels down, and binary data
    as a key; a set's members are in Python's iteration order, so a set of two members or more
    holds only ints, floats, bools and `None`, whose hashes are not salted;
  - `fuzz`: 200 random values of the Python test's `_VALUES`.
- `other_widths`: a few long strings at each of the `narrow` widths (`dumped` in that order).
  PyYAML keeps 80 for a width of 4 or less (`width > best_indent * 2`).
- `splitlines`: `str.splitlines(keepends=True)` (`keepends`) and `str.splitlines()` (`lines`) of
  texts made of Python's line breaks and look-alikes.
- `examples`: the inputs of `test_notebook_frontmatter.py`'s example tests, and more by hand:
  `split` (`name`, `text`, then `meta` and `body`, or `error`), `join` (`name`, `meta`, `body`,
  `text`) and `set_keys` (`name`, `text`, `updates`, then `result` or `error`), including notes
  whose uncuttable front matter holds binary data, sets and ordered maps, which Python writes
  back whole.
- `line_breaks`: the same for notes and values holding each of Python's line breaks (LF, CRLF, CR,
  `\\x0b`, `\\x0c`, `\\x1c` to `\\x1e`, `\\x85`, U+2028, U+2029) and characters that resemble
  one (`\\x1f`, a tab, U+00A0, U+3000, U+FEFF): fences found as `_parts` finds them, and
  `set_keys` cut where `_blocks` cuts. A `join` case also has the `split` of its text.
- `escapes`: front matters whose YAML makes Python raise an exception that is not a `YAMLError`
  (`split` and `set_keys` cases, as in `examples`): it leaves `split_front_matter` and `set_keys`
  as itself, past every caller that catches only `FrontMatterError`.
- `properties`: the hypothesis tests as a seeded corpus (`random.Random`, 600 cases each), with
  generators that mirror `_TEXT` (any character but U+0085 and the surrogates), `st.text()` (any
  character but the surrogates), `st.integers()`, `_VALUES` and `_LEARNER_VALUES`. Texts are
  hashed to keep the file under the 1 MB hook (`sha256`: the SHA-256 of the UTF-8 text, in hex):
  - `join_split`: `meta`, `body`, `sha256` of `join_front_matter(meta, body)`, and `split`:
    `null` when `split_front_matter` of it is exactly `(meta, body)`, else what it gave;
  - `set_keys_code`: `meta` (keys `[a-z_]{1,12}`), `body`, `updates`, `sha256` of
    `set_keys(join_front_matter(meta, body), updates)`, which Python wrote as
    `join_front_matter({**meta, **updates}, body)` (checked here), and `split` of it: `null` when
    exactly `({**meta, **updates}, body)`;
  - `set_keys_learner`: `lines`, each `[key, value, comment]`: indices into `learner_keys` and
    `learner_values`, and whether `# mine` follows the line; `updates`; and `sha256` of
    `set_keys(note, updates)` of the note `"---\\ntype: session\\nnotes: pending\\n"`, the lines,
    then `"---\\n\\nBody.\\n"`. Python's own assertions (every line kept, the keys merged, the body
    kept) are checked here.

A split's answer is `{"meta": [[key, value], ...], "body": body}` or `{"error": ...}`. An error is
`{"class": "FrontMatterError", "message": ..., "line": ...}`, or for another exception
`{"class": <its class>, "str": <its str()>}`.

Values are JSON: `null`, a bool, a string and a list are themselves; the rest are tagged:
`{"int": "<digits>"}`, `{"float": "<repr>"}`, `{"binary": "<hex>"}`, `{"date": [y, m, d]}`,
`{"datetime": {"naive": [y, m, d, H, M, S, us], "offset": <seconds east of UTC, or null>}}`,
`{"map": [[k, v], ...]}` (dict order), `{"set": [...]}` (in `dump`, Python's iteration order;
elsewhere sorted by their JSON, as the order is not Python's) and `{"pairs": [[k, v], ...]}`
(`!!omap` and `!!pairs`, empty ones included).

Left out: lone surrogates (a Python `str` may hold one, a Rust `String` cannot), so no generator
makes one; ints past 4300 digits (Python's `str()` refuses them); sets of two strings or more
(Python writes them in a salted hash order, the Rust port in file order, a ruling); and the
values the Rust port refuses to write where Python crashed or hung (a value holding itself, an
alias bomb), which the Rust tests pin as rulings.
"""

import datetime
import hashlib
import json
import random
import sys
from collections.abc import Mapping
from pathlib import Path
from typing import Any

import yaml

from vt_api.domain.notebook.frontmatter import (
    FrontMatterError,
    _dump,
    _PlainDumper,
    join_front_matter,
    set_keys,
    split_front_matter,
)

OUTPUT = Path(__file__).with_name("frontmatter.json")

WIDTHS = [80, 1000]
NARROW = [0, 1, 4, 5, 10, 20, 40, 79, 81]
CASES_PER_PROPERTY = 600

Meta = dict[str, object]
Updates = Mapping[str, object]

# Python's line breaks (`str.splitlines`), and characters that resemble one.
PY_BREAKS: list[tuple[str, str]] = [
    ("lf", "\n"),
    ("crlf", "\r\n"),
    ("cr", "\r"),
    ("vt", "\x0b"),
    ("ff", "\x0c"),
    ("fs", "\x1c"),
    ("gs", "\x1d"),
    ("rs", "\x1e"),
    ("nel", "\x85"),
    ("ls", "\u2028"),
    ("ps", "\u2029"),
]
LOOKALIKES: list[tuple[str, str]] = [
    ("us", "\x1f"),
    ("tab", "\t"),
    ("nbsp", "\xa0"),
    ("ideographic space", "\u3000"),
    ("bom", "\ufeff"),
]


# ---------------------------------------------------------------- tagging


# An empty `!!omap` or `!!pairs`: Python's empty list, which `tag` knows by its identity.
EMPTY_PAIRS: list[tuple[object, object]] = []


def tag(value: object, *, python_order: bool = False) -> object:
    """A value as JSON: itself for `None`, a bool, a str and a list, else tagged. A set's items
    are sorted by their JSON, or with `python_order` kept in Python's iteration order, which is
    the order `safe_dump` writes them in (`_deterministic` checks that it is the same from run to
    run)."""
    if value is None or isinstance(value, bool | str):
        return value
    if isinstance(value, int):
        return {"int": str(value)}
    if isinstance(value, float):
        return {"float": repr(value)}
    if isinstance(value, bytes):
        return {"binary": value.hex()}
    if isinstance(value, datetime.datetime):
        offset = value.utcoffset()
        if offset is not None:
            assert offset.microseconds == 0, value
        return {
            "datetime": {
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
        }
    if isinstance(value, datetime.date):
        return {"date": [value.year, value.month, value.day]}
    if isinstance(value, dict):
        return {
            "map": [
                [tag(key, python_order=python_order), tag(inner, python_order=python_order)]
                for key, inner in value.items()
            ]
        }
    if isinstance(value, set):
        items = [tag(item, python_order=python_order) for item in value]
        if python_order:
            assert _deterministic(value), value
            return {"set": items}
        return {"set": sorted(items, key=lambda item: json.dumps(item, sort_keys=True))}
    if isinstance(value, list):
        if value is EMPTY_PAIRS or any(isinstance(item, tuple) for item in value):
            return {
                "pairs": [
                    [tag(key, python_order=python_order), tag(inner, python_order=python_order)]
                    for key, inner in value
                ]
            }
        return [tag(item, python_order=python_order) for item in value]
    msg = f"a value the recorder does not tag: {value!r}"
    raise TypeError(msg)


def _deterministic(members: set[object]) -> bool:
    """Whether a set iterates in the same order in every run: one member, or members whose
    hashes are not salted (`str`, `bytes` and dates are)."""
    return len(members) < 2 or all(
        member is None or isinstance(member, int | float) for member in members
    )


def tag_meta(meta: Updates) -> list[list[object]]:
    return [[key, tag(value)] for key, value in meta.items()]


def raised(error: Exception) -> dict[str, object]:
    if isinstance(error, FrontMatterError):
        return {"class": "FrontMatterError", "message": error.message, "line": error.line}
    return {"class": type(error).__name__, "str": str(error)}


def record_split_of(text: str) -> dict[str, object]:
    try:
        meta, body = split_front_matter(text)
    except Exception as error:
        return {"error": raised(error)}
    return {"meta": tag_meta(meta), "body": body}


def dump(value: object, width: int) -> str:
    text = yaml.dump(value, Dumper=_PlainDumper, sort_keys=False, allow_unicode=True, width=width)
    assert isinstance(text, str)
    if width == 80 and isinstance(value, dict) and value:
        assert _dump(value) == text, value
    return text


# ---------------------------------------------------------------- dump: types


def _types() -> list[tuple[str, object]]:
    minus3 = datetime.timezone(datetime.timedelta(hours=-3))
    odd = datetime.timezone(datetime.timedelta(hours=5, minutes=30, seconds=15))
    scalars: list[tuple[str, object]] = [
        ("null", None),
        ("true", True),
        ("false", False),
        ("int 0", 0),
        ("int 12", 12),
        ("int -1", -1),
        ("int 493", 0o755),
        ("int 2**63", 2**63),
        ("int -10**30", -(10**30)),
        ("int of 300 digits", 10**299 + 7),
        ("float 0.0", 0.0),
        ("float -0.0", -0.0),
        ("float 1.0", 1.0),
        ("float 1.5", 1.5),
        ("float -1.5", -1.5),
        ("float 0.1", 0.1),
        ("float 100.0", 100.0),
        ("float 0.0001", 0.0001),
        ("float 1e-05", 1e-05),
        ("float 2.5e-10", 2.5e-10),
        ("float 123456789.0", 123456789.0),
        ("float 1e15", 1e15),
        ("float 1e16", 1e16),
        ("float 9999999999999998.0", 9999999999999998.0),
        ("float 1e22", 1e22),
        ("float 1e300", 1e300),
        ("float max", sys.float_info.max),
        ("float min subnormal", 5e-324),
        ("float pi", 3.141592653589793),
        ("float inf", float("inf")),
        ("float -inf", float("-inf")),
        ("float nan", float("nan")),
        ("str empty", ""),
        ("str word", "word"),
        ("str with spaces", "Gu\u00eda de entrevistas"),
        ("date", datetime.date(2026, 12, 1)),
        ("date year 1", datetime.date(1, 1, 1)),
        ("date year 9999", datetime.date(9999, 12, 31)),
        ("datetime naive", datetime.datetime(2026, 12, 1, 15, 30, 12)),
        ("datetime naive midnight", datetime.datetime(2026, 12, 1)),
        ("datetime microseconds", datetime.datetime(2026, 12, 1, 10, 0, 0, 123456)),
        ("datetime one microsecond", datetime.datetime(2026, 12, 1, 10, 0, 0, 1)),
        ("datetime -03:00", datetime.datetime(2026, 12, 1, 15, 30, 12, tzinfo=minus3)),
        ("datetime utc", datetime.datetime(2026, 12, 1, 15, 30, tzinfo=datetime.UTC)),
        (
            "datetime +14:00 with microseconds",
            datetime.datetime(
                2026, 1, 1, 0, 0, 0, 500000, tzinfo=datetime.timezone(datetime.timedelta(hours=14))
            ),
        ),
        ("datetime +05:30:15", datetime.datetime(2026, 12, 1, 10, 0, tzinfo=odd)),
        (
            "datetime -00:00:01",
            datetime.datetime(
                2026, 12, 1, tzinfo=datetime.timezone(datetime.timedelta(seconds=-1))
            ),
        ),
        ("datetime year 1", datetime.datetime(1, 1, 1)),
        ("empty list", []),
        ("empty dict", {}),
    ]
    cases: list[tuple[str, object]] = []
    for name, value in scalars:
        cases.append((f"{name} at the root", value))
        cases.append((f"{name} as a value", {"v": value}))
        cases.append((f"{name} as an item", [value]))
    cases.append(("every scalar in a list", [value for _, value in scalars]))
    cases.append(
        (
            "every scalar in a mapping",
            {f"k{index}": value for index, (_, value) in enumerate(scalars)},
        )
    )
    return cases


# ---------------------------------------------------------------- dump: strings

# Each character `write_double_quoted` escapes, by class.
ESCAPED: list[tuple[str, str]] = [
    ("nul", "\0"),
    ("bell", "\x07"),
    ("backspace", "\x08"),
    ("tab", "\t"),
    ("vertical tab", "\x0b"),
    ("form feed", "\x0c"),
    ("carriage return", "\r"),
    ("escape", "\x1b"),
    ("soh", "\x01"),
    ("file separator", "\x1c"),
    ("unit separator", "\x1f"),
    ("delete", "\x7f"),
    ("c1 0x80", "\x80"),
    ("c1 0x9f", "\x9f"),
    ("nel", "\x85"),
    ("nbsp", "\xa0"),
    ("line separator", "\u2028"),
    ("paragraph separator", "\u2029"),
    ("bom", "\ufeff"),
    ("ufffe", "\ufffe"),
    ("uffff", "\uffff"),
    ("ud7ff", "\ud7ff"),
    ("ue000", "\ue000"),
    ("ufffd", "\ufffd"),
    ("u10ffff", "\U0010ffff"),
    ("astral", "\U0001f600"),
    ("backslash", "\\"),
    ("double quote", '"'),
    ("single quote", "'"),
]

AWKWARD: list[tuple[str, str]] = [
    # long text
    ("150 characters of words", "word " * 29 + "word"),
    ("200 characters without a space", "x" * 200),
    ("words past 80 then a long word", "a " * 39 + "b" * 100),
    ("long word then words", "b" * 100 + " a" * 40),
    ("double spaces past 80", "ab  " * 40),
    ("a space at 80", "x" * 79 + " " + "y" * 10),
    ("a space at 81", "x" * 80 + " " + "y" * 10),
    ("400 characters of words", ("lorem ipsum dolor " * 23)[:400]),
    ("only spaces, 100", " " * 100),
    # several lines
    ("two lines", "line one\nline two"),
    ("three lines", "line one\nline two\nline three"),
    ("a blank line between", "a\n\nb"),
    ("two blank lines between", "a\n\n\nb"),
    ("a lone newline", "\n"),
    ("two newlines", "\n\n"),
    ("a leading newline", "\nleading break"),
    ("a trailing newline", "trailing break\n"),
    ("a space before a newline", "a \nb"),
    ("a space after a newline", "a\n b"),
    ("crlf inside", "a\r\nb"),
    ("long paragraphs", ("word " * 25 + "\n") * 3),
    ("long lines with a fence", "x " * 50 + "\n---\n" + "y " * 50),
    ("a fence between lines", "line one\n---\nevil: true"),
    ("a document end between lines", "a\n...\nb"),
    ("a list item between lines", "a\n- b\nc"),
    ("a comment between lines", "a\n# b\nc"),
    ("a key between lines", "a\nkey: value\nc"),
    ("nel inside", "a\x85b"),
    ("ls inside", "a\u2028b"),
    ("ps inside", "a\u2029b"),
    ("ls at the start", "\u2028a"),
    ("ls at the end", "a\u2028"),
    ("ls then a space", "a\u2028 b"),
    ("a space then ls", "a \u2028b"),
    ("ls and lf", "a\u2028\nb"),
    ("long text over ls", "word " * 20 + "\u2028" + "word " * 20),
    # leading and trailing spaces
    ("a leading space", " a"),
    ("a trailing space", "a "),
    ("one space", " "),
    ("two spaces", "  "),
    ("two spaces inside", "a  b"),
    ("a leading tab", "\ta"),
    ("a trailing tab", "a\t"),
    # hashes
    ("a hash", "#"),
    ("a comment", "# comment"),
    ("a hash after a space", "a #b"),
    ("a hash inside a word", "a#b"),
    ("a hash between spaces", "a # b"),
    ("a hash at the end", "a#"),
    # colons
    ("colon space inside", "a: b"),
    ("colon inside a word", "a:b"),
    ("a colon at the end", "a:"),
    ("a colon", ":"),
    ("colon space at the start", ": a"),
    ("colon at the start", ":a"),
    ("a url", "http://example.com/a?b=c#d"),
    ("foo: bar", "foo: bar"),
    # dashes and dots
    ("dash space at the start", "- a"),
    ("dash at the start", "-a"),
    ("a dash", "-"),
    ("two dashes", "--"),
    ("three dashes", "---"),
    ("three dashes then text", "--- a"),
    ("three dashes then a word", "---a"),
    ("three dots", "..."),
    ("four dots", "...."),
    ("dash between spaces", "a - b"),
    ("a list?", "- a list?"),
    # question marks
    ("a question mark", "?"),
    ("question space at the start", "? a"),
    ("question at the start", "?a"),
    ("question at the end", "a?"),
    ("question inside", "a?b"),
    # flow and other indicators
    ("brackets", "[a]"),
    ("braces", "{a}"),
    ("a comma", "a,b"),
    ("comma space", "a, b"),
    ("a bracket inside", "a[b"),
    ("an anchor", "&a"),
    ("an alias", "*a"),
    ("a tag", "!a"),
    ("a python tag", "!!python/object:os.system"),
    ("a pipe", "|"),
    ("a greater-than", ">"),
    ("a percent", "%"),
    ("an at sign", "@"),
    ("a backquote", "`"),
    ("a tilde inside", "a~b"),
    ("merge key", "<<"),
    ("value key", "="),
    ("two equals", "=="),
    # quotes
    ("single quote", "'"),
    ("double quote", '"'),
    ("it's", "it's"),
    ("say hi in quotes", 'say "hi"'),
    ("both quotes and a hash", "'quotes' and \"quotes\" and # hashes"),
    ("two single quotes", "''"),
    ("two double quotes", '""'),
    ("a quote at the start", "'a"),
    ("a quote then newline", "it's\nfine"),
    ("long text with quotes", "it's " * 30),
    # strings that resolve to another type
    *(
        (f"resolves {text!r}", text)
        for text in [
            "yes",
            "no",
            "No",
            "on",
            "off",
            "y",
            "n",
            "true",
            "False",
            "TRUE",
            "null",
            "Null",
            "NULL",
            "~",
            "123",
            "-1",
            "+1",
            "0755",
            "08",
            "0x1F",
            "0o17",
            "0b101",
            "1_000",
            "1.5",
            ".5",
            "1.",
            "1e5",
            "1.0e+5",
            "1_000.5",
            ".inf",
            "-.Inf",
            ".NaN",
            "._",
            "18:30",
            "190:20:30",
            "1:2:3",
            "2026-12-01",
            "2026-12-01 10:00:00",
            "2026-12-01T15:30:12-03:00",
            "2026-1-1",
            "2026-12-01 10:00:00 +5",
            "12abc",
            "1.10",
            "nil",
            "None",
        ]
    ),
    # past the BMP, U+FEFF, U+2028
    ("an emoji", "\U0001f600"),
    ("an emoji inside", "a\U0001f600b"),
    ("100 emoji", "\U0001f600" * 100),
    ("emoji words", "\U0001f600\U0001f600 " * 40),
    ("u10000", "\U00010000"),
    ("u10ffff alone", "\U0010ffff"),
    ("emoji and a nul", "\U0001f600\x00"),
    ("bom alone", "\ufeff"),
    ("bom at the start", "\ufeffa"),
    ("bom inside", "a\ufeffb"),
    ("ls alone", "\u2028"),
    ("ps alone", "\u2029"),
    ("nel alone", "\x85"),
    ("nbsp alone", "\xa0"),
    ("nbsp at the start", "\xa0a"),
    ("ideographic space", "a\u3000b"),
    ("combining accent", "e\u0301"),
    ("cjk 100", "\u4e2d\u6587" * 50),
    ("cjk words", "\u4e2d\u6587 " * 40),
    ("spanish", "\u00d1and\u00fa y ping\u00fcino"),
    ("private use", "\ue000\uf8ff"),
    ("soft hyphen", "a\u00adb"),
    # escapes forced, and long double-quoted text
    ("130 soh", "\x01" * 130),
    ("soh then words", "\x01" + "a " * 60),
    ("soh then long words", "\x01" + "word " * 30),
    ("tab words", "a\tb " * 30),
    ("backslashes in double quotes", "\\a\\\x01" * 20),
    ("double quote in double quotes", '"\x01"'),
    ("spaces then a break", "a  \n  b"),
    ("long text, space before a break", "word " * 20 + "\nnext"),
]


def _strings() -> list[tuple[str, object]]:
    texts = list(AWKWARD)
    for name, char in ESCAPED:
        texts.append((f"escaped {name} alone", char))
        texts.append((f"escaped {name} inside", f"a{char}b"))
        texts.append((f"escaped {name} at the start", f"{char}a"))
        texts.append((f"escaped {name} at the end", f"a{char}"))
    for name, char in PY_BREAKS:
        texts.append((f"python break {name} between fences", f"x{char}---{char}y"))
    cases: list[tuple[str, object]] = []
    for name, text in texts:
        cases.append((f"{name}, as a value", {"k": text}))
        cases.append((f"{name}, as a key", {text: "v"}))
    # Elsewhere, the awkward strings only (an escape is written the same at every place): at the
    # root, where a plain scalar ends the document with `...`, and, when long or over several
    # lines, as an item and two levels down, where folding and continuation lines indent.
    for name, text in AWKWARD:
        cases.append((f"{name}, at the root", text))
        if len(text) > 60 or any(char in text for char in "\n\x85\U00002028\U00002029"):
            cases.append((f"{name}, as an item", [text]))
            cases.append((f"{name}, two levels down", {"a": [{"b": text}]}))
    return cases


# ---------------------------------------------------------------- dump: keys


def _keys() -> list[tuple[str, object]]:
    keys: list[tuple[str, object]] = []
    for count in [120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130]:
        keys.append((f"{count} ascii", "k" * count))
    for count in [122, 123, 127, 128, 129]:
        keys.append((f"{count} e-acute", "\u00e9" * count))
        keys.append((f"{count} emoji", "\U0001f600" * count))
        keys.append((f"{count} with a leading hash", "#" + "k" * (count - 1)))
        keys.append((f"{count} with a quote", "it's" + "k" * (count - 4)))
        keys.append((f"{count} with a nul", "\x00" + "k" * (count - 1)))
    for digits in [121, 122, 123, 124]:
        keys.append((f"int of {digits} digits", 10 ** (digits - 1)))
    minus3 = datetime.timezone(datetime.timedelta(hours=-3))
    odd = datetime.timezone(datetime.timedelta(hours=5, minutes=30, seconds=15))
    keys += [
        ("empty", ""),
        ("a space", " "),
        ("dash", "-"),
        ("question mark", "?"),
        ("colon", ":"),
        ("dash space", "- a"),
        ("colon space", "a: b"),
        ("hash", "#"),
        ("null text", "null"),
        ("tilde", "~"),
        ("digits", "123"),
        ("true text", "true"),
        ("merge", "<<"),
        ("equals", "="),
        ("three dashes", "---"),
        ("two lines", "a\nb"),
        ("ls", "a\u2028b"),
        ("nel", "a\x85b"),
        ("trailing newline", "a\n"),
        ("long two lines", "word " * 30 + "\n" + "word " * 30),
        ("None", None),
        ("True", True),
        ("False", False),
        ("0", 0),
        ("-1", -1),
        ("1.5", 1.5),
        ("nan", float("nan")),
        ("inf", float("inf")),
        ("date", datetime.date(2026, 12, 1)),
        ("datetime naive", datetime.datetime(2026, 12, 1, 15, 30, 12)),
        ("datetime -03:00", datetime.datetime(2026, 12, 1, 15, 30, 12, tzinfo=minus3)),
        ("datetime +05:30:15", datetime.datetime(2026, 12, 1, 10, 0, tzinfo=odd)),
    ]
    cases: list[tuple[str, object]] = [(f"key {name}", {key: "v"}) for name, key in keys]
    cases.append(("ascii keys of 120 to 130 in one mapping", {"k" * n: n for n in range(120, 131)}))
    long_key = "k" * 130
    cases += [
        ("long key, list value", {long_key: [1, 2]}),
        ("long key, mapping value", {long_key: {"a": 1}}),
        ("long key, empty list", {long_key: []}),
        ("long key, empty mapping", {long_key: {}}),
        ("long key, null", {long_key: None}),
        ("long key, long value", {long_key: "word " * 30}),
        ("two-line key, mapping value", {"a\nb": {"c": [1]}}),
        ("long key in a list", [{long_key: 1, "b": 2}]),
        ("long key two levels down", {"a": [{long_key: "v"}]}),
        ("keys of every type", {None: 1, True: 2, 0: 3, 1.5: 4, "s": 5}),
    ]
    return cases


# ---------------------------------------------------------------- dump: collections


def _nested(depth: int, mapping: bool) -> object:
    value: object = "bottom"
    for _ in range(depth):
        value = {"k": value} if mapping else [value]
    return value


def _collections() -> list[tuple[str, object]]:
    shared = [1, "two", {"three": 3}]
    return [
        ("list of lists", [[1, 2], [3, [4, [5]]]]),
        ("lists of empty lists", [[[]], [], [[], []]]),
        ("mapping of mappings", {"a": {"b": {"c": 1}}}),
        ("list in a mapping", {"a": [1, 2], "b": 3}),
        ("mappings in a list", [{"a": 1, "b": 2}, {"c": 3}]),
        ("list in a mapping in a list", [{"a": [1, 2], "b": {"c": [3]}}]),
        ("list of lists of mappings", [[{"a": 1}], [{"b": [{"c": 2}]}]]),
        ("mapping, list, mapping, list", {"a": [{"b": [{"c": 1}]}]}),
        ("empties everywhere", [{}, [], {"a": {}}, {"b": []}, [[]], [{}]]),
        ("empty values", {"a": None, "b": "", "c": [], "d": {}}),
        ("empty key and value", {"": ""}),
        ("20 lists deep", _nested(20, mapping=False)),
        ("20 mappings deep", _nested(20, mapping=True)),
        ("a mapping of 60 keys", {f"key{index}": index for index in range(60)}),
        ("a list of 60 items", list(range(60))),
        ("one list written twice", {"a": shared, "b": shared, "c": [shared, shared]}),
        (
            "mistakes as the note-taker writes them",
            {
                "type": "session",
                "mistakes": [
                    {
                        "key": "past-simple-irregular",
                        "label": "Irregular past",
                        "examples": ["I goed to an interview.", "She buyed it."],
                    },
                    {"key": "articles", "label": "Articles", "examples": []},
                ],
                "notes_error": None,
            },
        ),
        (
            "long strings at every depth",
            {"a": "word " * 20, "b": ["word " * 20, {"c": "word " * 20, "d": ["word " * 20]}]},
        ),
    ]


# ---------------------------------------------------------------- dump: binary, sets, pairs


def _tagged() -> list[tuple[str, object]]:
    """Binary data, sets and `!!omap`/`!!pairs` (lists of tuples), which Python writes as
    `!!binary` literal blocks, `!!set` mappings to null, and lists of two-item lists."""
    binaries: list[tuple[str, object]] = [
        ("binary hi", b"hi"),
        ("binary empty", b""),
        ("binary nul", b"\x00"),
        ("binary of 57 bytes", b"x" * 57),
        ("binary of 58 bytes", b"x" * 58),
        ("binary of 256 bytes", bytes(range(256))),
    ]
    sets: list[tuple[str, object]] = [
        ("set empty", set()),
        ("set of 1", {1}),
        ("set of 1 2 3", {1, 2, 3}),
        ("set of 3 1 2", {3, 1, 2}),
        ("set of null, false, 2.5, -1", {None, False, 2.5, -1}),
        ("set of a word", {"x"}),
        ("set of a word needing quotes", {"yes"}),
        ("set of binary", {b"hi"}),
        ("set of a date", {datetime.date(2026, 12, 1)}),
        ("set of a long key", {"k" * 130}),
        ("set of two lines", {"a\nb"}),
        ("set of an empty string", {""}),
    ]
    pairs: list[tuple[str, object]] = [
        ("pairs a b", [("a", 1), ("b", 2)]),
        ("pairs repeated", [("a", 1), ("a", 2)]),
        ("pairs empty", EMPTY_PAIRS),
        ("pairs of null", [(1, None)]),
        ("pairs holding a list", [("k", [1, 2])]),
        ("pairs holding a mapping", [("k", {"x": 1})]),
        ("pairs holding pairs", [("k", [("x", 1)])]),
        ("pairs of long words", [("word " * 30, "v")]),
        ("pairs of binary and a set", [(b"hi", {1})]),
    ]
    cases: list[tuple[str, object]] = []
    for name, value in binaries + sets + pairs:
        cases.append((f"{name} at the root", value))
        cases.append((f"{name} as a value", {"k": value}))
        cases.append((f"{name} as an item", [value, 1]))
        cases.append((f"{name} three levels down", {"a": [{"b": [value]}]}))
    for name, value in binaries:
        cases.append((f"{name} as a key", {value: "v"}))
        cases.append((f"{name} as a key two levels down", {"a": [{value: "v"}]}))
    cases.append(
        (
            "all of them together",
            {"a": [b"hi", {1, 2}], "b": {"c": [("k", "v")]}, "d": set(), "e": EMPTY_PAIRS},
        )
    )
    return cases


# ---------------------------------------------------------------- random values


class Gen:
    """A seeded generator mirroring the Python test's strategies."""

    ASCII = "abcxyzABZ0189"
    PUNCTUATION = " -:#?,[]{}&*!|>'\"%@`.~=<\\/"
    BREAKS = "\t\n\r\x0b\x0c\x1c\x1d\x1e\x1f\u2028\u2029"
    CONTROLS = "\x00\x01\x07\x08\x1b\x7f\x80\x9f"
    BMP = (
        "\u00e9\u00f1\u00df\u0416\u4e2d\u0627\xa0\u3000"
        "\u0301\ufeff\ufffd\ufffe\uffff\ue000\ud7ff\u00ad"
    )
    ASTRAL = "\U0001f600\U00010000\U0010ffff\U000e0001\U0001d11e"
    WORDS = (
        "yes",
        "no",
        "null",
        "~",
        "123",
        "1.5",
        "0x1F",
        "18:30",
        "2026-12-01",
        "2026-12-01 10:00:00",
        ".inf",
        "true",
        "on",
        "-",
        "?",
        ":",
        "---",
        "...",
        "=",
        "<<",
        "- a",
        "a: b",
        "#c",
        "'q'",
        '"d"',
        "0755",
        "1_000",
        "+1",
        ".nan",
        "Null",
        "NO",
        "y",
    )

    def __init__(self, seed: int) -> None:
        self.rng = random.Random(seed)  # noqa: S311 (a fixed corpus, not a secret)

    def char(self, *, nel: bool) -> str:
        roll = self.rng.random()
        if roll < 0.35:
            return self.rng.choice(self.ASCII)
        if roll < 0.60:
            return self.rng.choice(self.PUNCTUATION + "   ")
        if roll < 0.70:
            return self.rng.choice(self.BREAKS + ("\x85" if nel else ""))
        if roll < 0.75:
            return self.rng.choice(self.CONTROLS)
        if roll < 0.87:
            return self.rng.choice(self.BMP)
        if roll < 0.96:
            return self.rng.choice(self.ASTRAL)
        while True:
            code = self.rng.randrange(0x110000)
            if 0xD800 <= code <= 0xDFFF or (code == 0x85 and not nel):
                continue
            return chr(code)

    def text(self, *, nel: bool, nonempty: bool = False) -> str:
        """`_TEXT` (`nel=False`) or `st.text()` (`nel=True`)."""
        if self.rng.random() < 0.1:
            word = self.rng.choice(self.WORDS)
            if word or not nonempty:
                return word
        roll = self.rng.random()
        if roll < 0.15:
            size = 0
        elif roll < 0.5:
            size = self.rng.randint(1, 3)
        elif roll < 0.88:
            size = self.rng.randint(4, 10)
        elif roll < 0.98:
            size = self.rng.randint(11, 30)
        else:
            size = self.rng.randint(31, 100)
        if nonempty:
            size = max(size, 1)
        return "".join(self.char(nel=nel) for _ in range(size))

    def integer(self) -> int:
        roll = self.rng.random()
        if roll < 0.6:
            return self.rng.randint(-100, 100)
        if roll < 0.8:
            return self.rng.randint(-(2**31), 2**31)
        return self.rng.choice([-1, 1]) * self.rng.randint(0, 10 ** self.rng.randint(1, 40))

    def leaf(self) -> object:
        roll = self.rng.random()
        if roll < 0.1:
            return None
        if roll < 0.2:
            return self.rng.random() < 0.5
        if roll < 0.45:
            return self.integer()
        return self.text(nel=False)

    def value(self) -> object:
        """`_VALUES`: leaves, and lists and dictionaries of at most 3, 8 leaves at most."""
        budget = [8]
        return self._value(0, budget)

    def _value(self, depth: int, budget: list[int]) -> object:
        if budget[0] <= 1 or self.rng.random() < 0.45 + 0.15 * depth:
            budget[0] -= 1
            return self.leaf()
        size = self.rng.randint(0, min(3, budget[0]))
        if self.rng.random() < 0.5:
            return [self._value(depth + 1, budget) for _ in range(size)]
        mapping: dict[str, object] = {}
        for _ in range(size):
            mapping[self.text(nel=False)] = self._value(depth + 1, budget)
        return mapping

    def mapping(self, keys: list[str], max_size: int, *, min_size: int = 0) -> Meta:
        size = self.rng.randint(min_size, min(max_size, len(keys)))
        return {key: self.value() for key in self.rng.sample(keys, size)}


UPDATE_KEYS = ["notes", "title", "summary", "mistakes"]
LEARNER_KEYS = ["mood", "time", "reviewed", "tags", "rating", "place", "aliases"]
LEARNER_VALUES = [
    "18:30",
    "no",
    "yes",
    "0755",
    "1.10",
    "2026-12-01",
    "2026-12-01T15:30:12-03:00",
    "~",
    "'quoted'",
    '"double"',
    "[english, practice]",
    "{a: 1, b: two}",
    "good  # with a comment",
]


def _fuzz_values() -> list[tuple[str, object]]:
    gen = Gen(5)
    return [(f"seed 5 #{index}", gen.value()) for index in range(200)]


def record_dumps(cases: list[tuple[str, object]]) -> list[dict[str, object]]:
    names = [name for name, _ in cases]
    assert len(names) == len(set(names)), [name for name in names if names.count(name) > 1]
    recorded: list[dict[str, object]] = []
    for name, value in cases:
        narrow, wide = (dump(value, width) for width in WIDTHS)
        recorded.append(
            {
                "name": name,
                "value": tag(value, python_order=True),
                "dumped": [narrow, None if wide == narrow else wide],
            }
        )
    return recorded


def record_other_widths() -> list[dict[str, object]]:
    texts: list[tuple[str, object]] = [
        ("words", {"k": "word " * 30}),
        ("no spaces", {"k": "x" * 100}),
        ("single-quoted lines", {"k": "it's " * 10 + "\n" + "it's " * 10}),
        ("double-quoted", {"k": "\x01" + "word " * 20}),
        ("double-quoted escapes", {"k": "\x01" * 40}),
        ("deep words", {"a": [{"b": "word " * 30}]}),
        ("root words", "word " * 30),
        ("a long key", {"k" * 50: "word " * 10}),
        ("binary data", {"k": bytes(range(100))}),
        ("pairs of words", {"k": [("word " * 10, "word " * 10)]}),
        ("a set of a long string", {"k": {"word " * 10}}),
    ]
    return [
        {
            "name": name,
            "value": tag(value, python_order=True),
            "dumped": [dump(value, width) for width in NARROW],
        }
        for name, value in texts
    ]


# ---------------------------------------------------------------- splitlines


def record_splitlines() -> list[dict[str, object]]:
    texts = [
        "",
        "a",
        "\n",
        "\r\n",
        "\r",
        "\r\r\n",
        "\n\r",
        "a\r\n\r\nb",
        "a\nb\n",
        "a\nb",
        "\n\n",
        "a\x1fb\x1f",
        "a\tb",
        "a\xa0b",
        *(f"a{char}b{char}" for _, char in PY_BREAKS),
        *(f"{char}{char}" for _, char in PY_BREAKS),
        *(f"{char}" for _, char in PY_BREAKS),
    ]
    rng = random.Random(7)  # noqa: S311 (a fixed corpus, not a secret)
    alphabet = ["a", " ", "\t", "\x1f", "\xa0", *(char for _, char in PY_BREAKS)]
    for _ in range(200):
        texts.append("".join(rng.choice(alphabet) for _ in range(rng.randint(0, 12))))
    unique = list(dict.fromkeys(texts))
    return [
        {"text": text, "keepends": text.splitlines(keepends=True), "lines": text.splitlines()}
        for text in unique
    ]


# ---------------------------------------------------------------- examples

LEARNER_NOTE = (
    "---\n"
    "type: session\n"
    "started: '2026-12-01T15:30:12-03:00'\n"
    "mood: good\n"
    "notes: pending\n"
    "notes_attempts: 0\n"
    "notes_error: null\n"
    "---\n"
)
LEARNER_BODY = (
    "\n## Conversation\n\n"
    "**You:** Yesterday I goed to an interview.\n\n"
    "**Tutor:** That sounds exciting!\n\n"
    "My own paragraph, added in Obsidian.  \n"
    "---\n"
    "A rule above, and no newline at the end"
)
CRLF_NOTE = "---\r\ntype: session\r\nmood: good\r\n---\r\n\r\n## Conversation\r\n\r\nMine.\r\n"
UNCUTTABLE = [
    (
        "flow-mapping-over-lines",
        "type: session\nmeta: {a: 1,\nb: 2}\nmood: '18:30'\nnotes: pending\n",
    ),
    ("flow-sequence-over-lines", "type: session\ntags: [english,\npractice]\nnotes: pending\n"),
    ("complex-key", "type: session\n? mood\n: good\nnotes: pending\n"),
    (
        "anchor-and-alias",
        "type: session\nbase: &shared\n  level: B1\nother: *shared\nnotes: pending\n",
    ),
    ("json-object", '{"type": "session", "mood": "good", "notes": "pending"}\n'),
    ("duplicate-key", "type: session\nmood: good\nmood: bad\nnotes: pending\n"),
    ("indented-mapping", "  type: session\n  mood: good\n  notes: pending\n"),
]
MISTAKES = [{"key": "past-simple-irregular", "label": "Irregular past", "examples": ["a"]}]

SPLIT_EXAMPLES: list[tuple[str, str]] = [
    ("learner note", LEARNER_NOTE + LEARNER_BODY),
    ("empty text", ""),
    ("just a note", "Just a note.\n"),
    ("a rule later", "# Title\n\n---\na: 1\n---\n"),
    ("an opening line with text", "--- not front matter\na: 1\n---\n"),
    ("a list", "---\n- a\n- b\n---\nbody\n"),
    ("a string", "---\njust a string\n---\nbody\n"),
    ("a number", "---\n42\n---\nbody\n"),
    ("a set", "---\n!!set {a, b}\n---\nbody\n"),
    ("an omap", "---\n!!omap [a: 1]\n---\nbody\n"),
    ("null", "---\nnull\n---\nbody\n"),
    ("a tilde", "---\n~\n---\nbody\n"),
    (
        "an unclosed bracket",
        (
            "---\n"
            "type: progress\n"
            "focus: Irregular past\n"
            "advice: [Think of the verb first, Read aloud}\n"
            "updated: 2026-12-01\n"
            "---\n"
            "\n"
            "This space is yours.\n"
        ),
    ),
    ("no lines", "---\n---\nbody\n"),
    ("a blank line", "---\n\n---\nbody\n"),
    ("only a comment", "---\n# only a comment\n---\nbody\n"),
    ("keys then body, never closed", "---\ntype: session\nnotes: pending\n\nMy note.\n"),
    ("the opening line only", "---\n"),
    ("the opening line without a newline", "---"),
    ("crlf", CRLF_NOTE),
    ("crlf error", "---\r\ntype: progress\r\nadvice: [a, b}\r\nfocus: x\r\n---\r\nbody\r\n"),
    ("a python tag", "---\ntitle: !!python/object/apply:os.system ['echo hi']\n---\nbody\n"),
    ("the first closing line", "---\na: 1\n---\nb: 2\n---\n"),
    ("a closing line at the end", "---\na: 1\n---"),
    ("both lines without newlines", "---\n---"),
    ("cr only", "---\rnotes: pending\rmood: good\r---\rBody.\r"),
    ("a bom before the opening line", "\ufeff---\na: 1\n---\nbody\n"),
    ("a space after the opening line", "--- \na: 1\n---\nbody\n"),
    ("a space after the closing line", "---\na: 1\n--- \nbody\n"),
    ("a tab after the closing line", "---\na: 1\n---\t\nbody\n"),
    ("four dashes closing", "---\na: 1\n----\nbody\n"),
    ("an indented closing line", "---\na: 1\n ---\nb: 2\n---\nbody\n"),
    ("a document end instead", "---\na: 1\n...\nbody\n"),
    ("crlf then a lone cr", "---\r\na: 1\r\r\n---\r\nbody"),
    ("int and str keys printing the same", "---\n1: a\n'1': b\nx: c\n---\n"),
    ("bool and int keys", "---\n1: a\ntrue: b\n---\n"),
    (
        "keys of every type",
        (
            "---\n"
            "~: a\n"
            "1.5: b\n"
            ".nan: c\n"
            "1e3: d\n"
            "2026-12-01: e\n"
            "2026-12-01 10:00:00-03:00: f\n"
            "0x1F: g\n"
            "no: h\n"
            "---\n"
        ),
    ),
    ("a binary key", "---\n? !!binary aGk=\n: x\n---\n"),
    ("an unhashable key", "---\n[a, b]: 1\n---\n"),
    ("a mapping key", "---\n? {a: 1}\n: x\n---\n"),
    (
        "values of every type",
        (
            "---\n"
            "a: 18:30\n"
            "b: no\n"
            "c: 0755\n"
            "d: 1.10\n"
            "e: 2026-12-01\n"
            "f: 2026-12-01T15:30:12-03:00\n"
            "g: ~\n"
            "h: .inf\n"
            "i: -.inf\n"
            "j: !!binary aGk=\n"
            "k: !!set {x, y}\n"
            "l: !!omap [p: 1, q: 2]\n"
            "m: !!pairs [p: 1, p: 2]\n"
            "n: [english, practice]\n"
            "o: {a: 1, b: two}\n"
            "p: 2026-12-01 10:00:00.1234567Z\n"
            "---\n"
        ),
    ),
    ("a merge", "---\nbase: &b {x: 1, y: 2}\nother:\n  <<: *b\n  y: 3\n---\n"),
    ("an undefined alias", "---\na: *x\n---\n"),
    ("a duplicate anchor", "---\na: &x 1\nb: &x 2\n---\n"),
    ("two documents", "---\na: 1\n...\n---\n"),
    ("tab indentation", "---\na:\n\tb: 1\n---\n"),
    ("a control character", "---\na: \x07\n---\n"),
    ("a nul", "---\na: b\x00\n---\n"),
    ("a bom inside", "---\na: b\ufeffc\n---\n"),
    ("a bom at the start of the yaml", "---\n\ufeffa: 1\n---\n"),
    ("nel inside a value", "---\na: b\x85c\n---\n"),
    ("a key of 1025", "---\n" + "k" * 1025 + ": v\n---\n"),
    ("a deep flow sequence", "---\na: " + "[" * 50 + "]" * 50 + "\n---\n"),
    ("yaml directive", "---\n%YAML 1.1\n---\n"),
    ("a literal block", "---\na: |\n  line one\n  line two\nb: >-\n  folded\n  text\n---\n"),
    ("a comment after a value", "---\nmood: good  # with a comment\n---\n"),
    ("only a key", "---\nnotes:\n---\n"),
    ("a value without a key", "---\n: x\n---\n"),
    ("a second document", "---\na: 1\n...\nb: 2\n---\n"),
    (
        "learner values",
        "---\n"
        + "".join(f"k{index}: {value}\n" for index, value in enumerate(LEARNER_VALUES))
        + "---\n",
    ),
]

JOIN_EXAMPLES: list[tuple[str, Updates, str]] = [
    ("a guide", {"type": "guide", "title": "Gu\u00eda de entrevistas"}, "\nBody.\n"),
    ("key order", {"zeta": 1, "alpha": 2, "mid": 3}, ""),
    ("no keys", {}, "body\n"),
    ("no keys, no body", {}, ""),
    *(
        (f"model text {value!r}", {"type": "session", "title": value}, "\n## Conversation\n")
        for value in [
            "foo: bar",
            "line one\n---\nevil: true",
            "- a list?",
            "!!python/object:os.system",
            "'quotes' and \"quotes\" and # hashes",
            "",
        ]
    ),
    (
        "a session note",
        {
            "type": "session",
            "started": datetime.datetime(
                2026, 12, 1, 15, 30, 12, tzinfo=datetime.timezone(datetime.timedelta(hours=-3))
            ),
            "notes": "pending",
            "notes_attempts": 0,
            "notes_error": None,
        },
        "\n## Conversation\n",
    ),
    ("mistakes", {"mistakes": MISTAKES}, ""),
    ("keys that need quotes", {"a: b": 1, "- x": 2, "": 3, "123": 4, "yes": 5, "k" * 130: 6}, "b"),
    ("a crlf body", {"a": 1}, "\r\nx\r\n"),
    ("a body that starts with a fence", {"a": 1}, "---\nb: 2\n---\n"),
    ("a body without a newline", {"a": 1}, "end"),
    ("a float and a date", {"f": 1e16, "d": datetime.date(2026, 12, 1), "n": float("nan")}, ""),
]

SET_KEYS_EXAMPLES: list[tuple[str, str, Updates]] = [
    ("learner note, notes and title", LEARNER_NOTE + LEARNER_BODY, {"notes": "done", "title": "T"}),
    (
        "learner note, nested and null",
        LEARNER_NOTE + LEARNER_BODY,
        {"notes_attempts": 1, "notes_error": None, "mistakes": MISTAKES},
    ),
    ("broken front matter", "---\ntitle: [a, b}\n---\nbody\n", {"notes": "done"}),
    ("empty front matter", "---\n---\nbody\n", {"notes": "done"}),
    ("never closed", "---\ntype: session\nmood: good\n\nMy note.\n", {"notes": "done"}),
    ("crlf", CRLF_NOTE, {"notes": "done"}),
    ("crlf, type and notes", CRLF_NOTE, {"type": "session", "notes": "done"}),
    ("cr only", "---\rnotes: pending\rmood: good\r---\rBody.\r", {"notes": "done", "title": "T"}),
    *(
        (
            f"learner line {name}",
            f"---\ntype: session\n{line}\nnotes: pending\n---\n\n## Conversation\n",
            {"notes": "done", "title": "T"},
        )
        for name, line in [
            ("clock-time", "time: 18:30"),
            ("yes-no", "reviewed: no"),
            ("unquoted-date", "started: 2026-12-01T15:30:12-03:00"),
            ("comment", "# my own reminder"),
        ]
    ),
    (
        "an agent list",
        (
            "---\n"
            "type: session\n"
            "mistakes:\n"
            "- key: articles\n"
            "  label: Articles\n"
            "# a learner's comment after the list\n"
            "\n"
            "mood: good\n"
            "---\n"
            "\n"
            "Body.\n"
        ),
        {"mistakes": [{"key": "past-simple-irregular", "label": "Irregular past", "examples": []}]},
    ),
    ("no updates", LEARNER_NOTE + LEARNER_BODY, {}),
    *(
        (
            f"uncuttable {name}",
            f"---\n{front_matter}---\n\nMy own paragraph.\n",
            {"notes": "done", "title": "T"},
        )
        for name, front_matter in UNCUTTABLE
    ),
    ("no front matter, no updates", "Just text", {}),
    ("no front matter", "Just text\n", {"notes": "done"}),
    ("empty text", "", {"notes": "done"}),
    ("an int key updated by its text", "---\n1: a\nnotes: pending\n---\n", {"1": "b"}),
    ("a bool key updated by its text", "---\nTrue: a\nnotes: pending\n---\n", {"True": 1}),
    ("keys printing the same", "---\n1: a\n'1': b\nnotes: pending\n---\n", {"notes": "done"}),
    ("a quoted key", '---\n"notes": pending\nmood: good\n---\n', {"notes": "done"}),
    (
        "comments before the first key",
        "# header\n\ntype: session\nnotes: pending\n",
        {"notes": "done"},
    ),
    (
        "a leading comment",
        "---\n# header\n\ntype: session\nnotes: pending\n---\n",
        {"notes": "done", "title": "T"},
    ),
    ("only comments", "---\n# one\n# two\n---\nbody", {"notes": "done"}),
    ("a key without a value", "---\nnotes:\nmood: good\n---\n", {"notes": "done"}),
    (
        "a trailing comment",
        "---\nnotes: pending\n# after\n\n# more\n---\n",
        {"notes": "done", "title": "T"},
    ),
    ("indented continuation", "---\nnotes:\n  a: 1\n  b: 2\nmood: good\n---\n", {"notes": None}),
    ("an inline comment", "---\nnotes: pending # mine\nmood: good\n---\n", {"notes": "done"}),
    ("a key needing quotes", "---\nmood: good\n---\n", {"a: b": 1, "- x": 2}),
    ("a key of 130", "---\nmood: good\n---\n", {"k" * 130: "v"}),
    (
        "a multi-line value",
        "---\ntitle: old\n# kept\nmood: good\n---\n",
        {"title": "line one\nline two"},
    ),
    ("updates in their own order", "---\nb: 1\na: 2\n---\n", {"c": 3, "a": 4, "d": 5, "b": 6}),
    ("a document end line", "---\na: 1\n...\nb: 2\n---\n", {"a": 3}),
    (
        "a learner's binary, kept",
        "---\ndata: !!binary aGk=\nnotes: pending\n---\n",
        {"notes": "done"},
    ),
    ("a learner's set, kept", "---\nset: !!set {a, b}\nnotes: pending\n---\n", {"notes": "done"}),
    (
        "a learner's omap, kept",
        "---\nomap: !!omap [a: 1]\nnotes: pending\n---\n",
        {"notes": "done"},
    ),
    (
        "a learner's date and time, rewritten",
        "---\nd: 2026-12-01\nt: 2026-12-01T15:30:12-03:00\nmood: good\nmood: bad\n---\n",
        {"notes": "done"},
    ),
    (
        "a deep flow sequence",
        "---\na: " + "[" * 50 + "]" * 50 + "\nnotes: pending\n---\n",
        {"notes": "done"},
    ),
    ("tab-indented continuation", "---\na:\n\t- 1\nnotes: pending\n---\n", {"notes": "done"}),
    ("a dash item at the start", "---\n- a\nnotes: pending\n---\n", {"notes": "done"}),
    (
        "a list under a key, then a key",
        "---\ntags:\n- a\n- b\nnotes: pending\n---\n",
        {"tags": ["c"]},
    ),
    *(
        (
            f"a learner's {name}, rewritten",
            f"---\ndata: {yaml_text}\nmood: good\nmood: bad\n---\nbody\n",
            {"notes": "done"},
        )
        for name, yaml_text in [
            ("binary", "!!binary aGk="),
            ("empty binary", '!!binary ""'),
            ("set of a word", "!!set {x}"),
            ("set of 1 2 3", "!!set {1, 2, 3}"),
            ("empty set", "!!set {}"),
            ("omap", "!!omap [{b: 1}]"),
            ("empty omap", "!!omap []"),
            ("pairs", "!!pairs [a: 1, a: 2]"),
            ("nested binary and set", "[!!binary aGk=, !!set {1}, !!omap [k: v]]"),
        ]
    ),
    (
        "a tab-indented single-quoted continuation",
        "---\ntitle: 'x\n\ty'\nnotes: pending\n---\n",
        {"notes": "done"},
    ),
    (
        "a tab-indented double-quoted continuation",
        '---\ntitle: "x\n\ty"\nnotes: pending\n---\n',
        {"title": "new"},
    ),
    (
        "a tab-indented flow continuation",
        "---\ntags: [english,\n\tpractice]\nnotes: pending\n---\n",
        {"notes": "done"},
    ),
]


def record_set_keys(name: str, text: str, updates: Updates) -> dict[str, object]:
    case: dict[str, object] = {"name": name, "text": text, "updates": tag_meta(updates)}
    try:
        case["result"] = set_keys(text, updates)
    except Exception as error:
        case["error"] = raised(error)
    return case


def record_examples() -> dict[str, list[dict[str, object]]]:
    for cases in (SPLIT_EXAMPLES, JOIN_EXAMPLES, SET_KEYS_EXAMPLES):
        names = [case[0] for case in cases]
        assert len(names) == len(set(names)), [name for name in names if names.count(name) > 1]
    return {
        "split": [
            {"name": name, "text": text, **record_split_of(text)} for name, text in SPLIT_EXAMPLES
        ],
        "join": [
            {
                "name": name,
                "meta": tag_meta(meta),
                "body": body,
                "text": join_front_matter(meta, body),
            }
            for name, meta, body in JOIN_EXAMPLES
        ],
        "set_keys": [
            record_set_keys(name, text, updates) for name, text, updates in SET_KEYS_EXAMPLES
        ],
    }


# ---------------------------------------------------------------- line breaks


def record_line_breaks() -> dict[str, list[dict[str, object]]]:
    split: list[dict[str, object]] = []
    join: list[dict[str, object]] = []
    cuts: list[dict[str, object]] = []
    for name, b in PY_BREAKS + LOOKALIKES:
        texts = [
            ("every line", f"---{b}a: 1{b}---{b}body{b}"),
            ("before the closing line", f"---\na: 1{b}---\nbody\n"),
            ("after the closing line", f"---\na: 1\n---{b}body\n"),
            ("after the opening line", f"---{b}a: 1\n---\nbody\n"),
            ("empty front matter", f"---{b}---\nbody"),
            ("in a quoted value", f"---\ntitle: 'x{b}y'\n---\nbody{b}"),
            ("a fence in a quoted value", f'---\ntitle: "x{b}---{b}y"\nmood: good\n---\nbody\n'),
            ("in a plain value", f"---\ntitle: x{b}y\n---\n"),
            ("between keys", f"---\na: 1{b}b: 2\n---\n"),
            ("in the body", f"---\na: 1\n---\nx{b}---{b}y"),
            ("a line of it", f"---\na: 1\n{b}\nb: 2\n---\n"),
        ]
        split += [
            {"name": f"{name}: {what}", "text": text, **record_split_of(text)}
            for what, text in texts
        ]
        metas: list[tuple[str, Updates, str]] = [
            ("in a value", {"title": f"x{b}y"}, "body"),
            ("fences in a value", {"title": f"x{b}---{b}y", "mood": "good"}, "body"),
            ("a value of it", {"title": b}, ""),
            ("at a value's ends", {"title": f"{b}x{b}"}, ""),
            ("in a key", {f"k{b}": 1, "b": 2}, ""),
            ("in a list", {"tags": [f"a{b}b", b]}, ""),
            ("in the body", {"a": 1}, f"b{b}---{b}"),
        ]
        for what, meta, body in metas:
            text = join_front_matter(meta, body)
            join.append(
                {
                    "name": f"{name}: {what}",
                    "meta": tag_meta(meta),
                    "body": body,
                    "text": text,
                    "split": record_split_of(text),
                }
            )
        notes = [
            (
                "between keys",
                f"---\ntype: session{b}mood: good\nnotes: pending\n---\nbody{b}",
                {"notes": "done", "title": f"T{b}"},
            ),
            ("ending the last kept line", f"---\nnotes: pending{b}---\nbody\n", {"title": "T"}),
            (
                "ending every line",
                f"---{b}type: session{b}notes: pending{b}---{b}body",
                {"notes": "done", "title": "T"},
            ),
            ("a line of it", f"---\ntype: session\n{b}\nnotes: pending\n---\n", {"notes": "done"}),
            (
                "after a comment",
                f"---\ntype: session\nmood: good # c{b}notes: pending\n---\n",
                {"notes": "done"},
            ),
            (
                "in a quoted value",
                f"---\ntype: session\ntitle: 'a{b}b'\nnotes: pending\n---\n",
                {"title": "new"},
            ),
            (
                "starting a line",
                f"---\ntype: session\n{b}mood: good\nnotes: pending\n---\n",
                {"notes": "done"},
            ),
            (
                "in a value updated",
                "---\ntitle: old\nnotes: pending\n---\n",
                {"title": f"a{b}---{b}b"},
            ),
        ]
        cuts += [record_set_keys(f"{name}: {what}", text, updates) for what, text, updates in notes]
    return {"split": split, "join": join, "set_keys": cuts}


# ---------------------------------------------------------------- escapes

ESCAPES: list[tuple[str, str]] = [
    ("an impossible day", "type: x\nday: 2026-02-30\n"),
    ("an impossible month", "a: 2026-13-01\n"),
    ("bool maybe", "a: !!bool maybe\n"),
    ("an empty int", "a: 1\nb: !!int ''\n"),
    ("an int of x", "a: !!int x\n"),
    ("a float of x", "a: !!float x\n"),
    ("a timestamp of x", "x: !!timestamp x\n"),
    ("4301 digits", "a: " + "1" * 4301 + "\n"),
    ("a code point past the last, read again by pure PyYAML", 'a: 1\nb: "\\U00110000"\n'),
]


def record_escapes() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    for name, source in ESCAPES:
        note = f"---\n{source}---\nbody\n"
        split = record_split_of(note)
        assert "error" in split, name
        cases.append({"name": name, "text": note, **split})
        if len(note) < 100:
            cases.append(record_set_keys(f"{name}, set_keys", note, {"notes": "done"}))
    for case in cases:
        error = case["error"]
        assert isinstance(error, dict), case
        assert error["class"] != "FrontMatterError", case
    return cases


# ---------------------------------------------------------------- properties


def _same(recorded: dict[str, object], meta: Updates, body: str) -> bool:
    return recorded == {"meta": tag_meta(meta), "body": body}


def record_join_split() -> list[dict[str, object]]:
    gen = Gen(1)
    cases: list[dict[str, object]] = []
    differ = 0
    for _ in range(CASES_PER_PROPERTY):
        size = gen.rng.randint(0, 4)
        meta: Meta = {}
        for _ in range(size):
            meta[gen.text(nel=False, nonempty=True)] = gen.value()
        body = gen.text(nel=True)
        text = join_front_matter(meta, body)
        split = record_split_of(text)
        same = _same(split, meta, body)
        differ += not same
        cases.append(
            {
                "meta": tag_meta(meta),
                "body": body,
                "sha256": _sha256(text),
                "split": None if same else split,
            }
        )
    print(f"join_split: {differ} of {len(cases)} do not round-trip exactly")
    return cases


def _code_key(gen: Gen) -> str:
    if gen.rng.random() < 0.25:
        return gen.rng.choice(UPDATE_KEYS)
    return "".join(
        gen.rng.choice("abcdefghijklmnopqrstuvwxyz_") for _ in range(gen.rng.randint(1, 12))
    )


def record_set_keys_code() -> list[dict[str, object]]:
    gen = Gen(2)
    cases: list[dict[str, object]] = []
    differ = 0
    for _ in range(CASES_PER_PROPERTY):
        meta: Meta = {}
        for _ in range(gen.rng.randint(0, 5)):
            meta[_code_key(gen)] = gen.value()
        body = gen.text(nel=True)
        updates = gen.mapping(UPDATE_KEYS, 4)
        note = join_front_matter(meta, body)
        text = set_keys(note, updates)
        merged = {**meta, **updates}
        assert text == join_front_matter(merged, body), (meta, body, updates)
        split = record_split_of(text)
        same = _same(split, merged, body)
        differ += not same
        cases.append(
            {
                "meta": tag_meta(meta),
                "body": body,
                "updates": tag_meta(updates),
                "sha256": _sha256(text),
                "split": None if same else split,
            }
        )
    print(f"set_keys_code: {differ} of {len(cases)} do not split back exactly")
    return cases


def learner_line(key: int, value: int, comment: bool) -> str:
    """A line as the Python test writes it: `key: value`, maybe followed by `# mine`."""
    return f"{LEARNER_KEYS[key]}: {LEARNER_VALUES[value]}\n" + ("# mine\n" if comment else "")


def _sha256(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def record_set_keys_learner() -> list[dict[str, object]]:
    gen = Gen(3)
    cases: list[dict[str, object]] = []
    for _ in range(CASES_PER_PROPERTY):
        keys = gen.rng.sample(range(len(LEARNER_KEYS)), gen.rng.randint(0, 6))
        picked = [
            (key, gen.rng.randrange(len(LEARNER_VALUES)), gen.rng.random() < 0.5) for key in keys
        ]
        lines = [learner_line(*line) for line in picked]
        updates = gen.mapping(["notes", "title", "mistakes"], 3, min_size=1)
        note = "---\ntype: session\nnotes: pending\n" + "".join(lines) + "---\n\nBody.\n"
        text = set_keys(note, updates)
        assert all(line in text for line in lines), (lines, text)
        before, _ = split_front_matter(note)
        meta, body = split_front_matter(text)
        assert meta == {**before, **updates}, (note, updates)
        assert body == "\nBody.\n"
        cases.append(
            {
                "lines": [list(line) for line in picked],
                "updates": tag_meta(updates),
                "sha256": _sha256(text),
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


def _sections(sections: dict[str, list[Any]]) -> str:
    return (
        "{\n"
        + ",\n".join(f"{json.dumps(name)}: {_block(cases)}" for name, cases in sections.items())
        + "\n}"
    )


def _dump_golden(golden: dict[str, Any]) -> str:
    parts = [
        f'"versions": {_line(golden["versions"])}',
        f'"widths": {_line(golden["widths"])}',
        f'"narrow": {_line(golden["narrow"])}',
        f'"learner_keys": {_line(golden["learner_keys"])}',
        f'"learner_values": {_line(golden["learner_values"])}',
        f'"dump": {_sections(golden["dump"])}',
        f'"other_widths": {_block(golden["other_widths"])}',
        f'"splitlines": {_block(golden["splitlines"])}',
        f'"examples": {_sections(golden["examples"])}',
        f'"line_breaks": {_sections(golden["line_breaks"])}',
        f'"escapes": {_block(golden["escapes"])}',
        f'"properties": {_sections(golden["properties"])}',
    ]
    return "{\n" + ",\n".join(parts) + "\n}\n"


def main() -> None:
    assert yaml.__version__ == "6.0.3", yaml.__version__
    assert yaml.__with_libyaml__
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    golden: dict[str, Any] = {
        "versions": {
            "pyyaml": yaml.__version__,
            "python": ".".join(str(part) for part in sys.version_info[:3]),
        },
        "widths": WIDTHS,
        "narrow": NARROW,
        "learner_keys": LEARNER_KEYS,
        "learner_values": LEARNER_VALUES,
        "dump": {
            "types": record_dumps(_types()),
            "strings": record_dumps(_strings()),
            "keys": record_dumps(_keys()),
            "collections": record_dumps(_collections()),
            "tagged": record_dumps(_tagged()),
            "fuzz": record_dumps(_fuzz_values()),
        },
        "other_widths": record_other_widths(),
        "splitlines": record_splitlines(),
        "examples": record_examples(),
        "line_breaks": record_line_breaks(),
        "escapes": record_escapes(),
        "properties": {
            "join_split": record_join_split(),
            "set_keys_code": record_set_keys_code(),
            "set_keys_learner": record_set_keys_learner(),
        },
    }
    text = _dump_golden(golden)
    assert json.loads(text) == golden
    OUTPUT.write_text(text, encoding="utf-8")
    sizes = {name: len(_line(golden[name]).encode()) for name in golden}
    print(f"{OUTPUT.name}: {len(text.encode())} bytes", sizes)
    for section in ("dump", "properties", "examples", "line_breaks"):
        print(
            section, {name: len(_line(cases).encode()) for name, cases in golden[section].items()}
        )


if __name__ == "__main__":
    main()
