"""Record `pyyaml_libyaml.json`: what `yaml.load(text, Loader=yaml.CSafeLoader)` makes of a corpus
of YAML texts, for `services/api/tests/pyyaml_libyaml.rs`. That is libyaml 0.2.5 (bundled with
PyYAML 6.0.3) for the events, PyYAML's Cython composer, and PyYAML's pure-Python
`SafeConstructor`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_pyyaml.py

Every text is loaded by `CSafeLoader` alone: never through `frontmatter._safe_load`'s fallback to
the pure `safe_load`. A second run through `_Observed`, a `CSafeLoader` that only watches (which
lists `!!omap` and `!!pairs` built, and which node's construction raised), must end the same way.

The sections:
- `versions`: PyYAML's and libyaml's.
- `load`: cases by topic, each `name` and `text`, then either
  - `value`, the value tagged as JSON (below), with `str` and `repr`, Python's `str()` and `repr()`
    of it. Both are `null` where the Rust side may print otherwise: a set of two items or more
    (Python prints in hash order, the Rust ruling in file order), a value holding itself, and an
    int past 4300 digits (Python's `str()` raises);
  - or `error`: the exception's `class`, `yaml_error` (whether it is a `YAMLError`), its `str()`,
    and the attributes `frontmatter._load` reads: `problem`, `problem_mark`, `context`,
    `context_mark` (marks as `[index, line, column]`, 0-based; `null` where the exception has no
    such attribute, as `ReaderError`). A `ComposerError` also has `pure`: the `problem` and
    `context` of the pure composer (`yaml.compose(text, Loader=yaml.SafeLoader)`), whose messages
    the Rust composer keeps; its marks are checked to be libyaml's. An exception that is not a
    `YAMLError` has `node_line`: the 0-based line of the start of the node whose construction
    raised it.
  The audit added `simple_keys` (keys of 1024 and 1025 characters of 2 and 4 bytes, whose `str`
  and `repr` are left out to keep the golden small), `marks` (every kind of error after line
  breaks and characters past ASCII), `binary` (Python 3.14's `binascii`, fixed and random),
  `timestamps`, and `fuzz` (random flow documents).
- `resolve`: `Resolver.resolve(ScalarNode, value, implicit)` for values and the four `implicit`
  pairs, and random texts of the characters the resolvers look at.
- `equality`: texts loading to a list, with `items` (each item's YAML, for messages) and `equal`,
  the matrix of `items[i] == items[j]` in Python.
- `events`: the events of `yaml.parse(text, Loader=yaml.CSafeLoader)`, with their marks.

The file holds one case per line.

Tagged values: `{"null": null}`, `{"bool": b}`, `{"int": "<digits>"}`, `{"float": "<repr>"}`,
`{"str": s}`, `{"binary": "<hex>"}`, `{"date": [y, m, d]}`, `{"datetime": {"naive": [y, m, d, H, M,
S, us], "offset": <seconds east of UTC, or null>, "iso": dt.isoformat(), "str": str(dt)}}`,
`{"seq": [...]}`, `{"map": [[k, v], ...]}` (dict order), `{"set": [...]}` (sorted by their JSON, as
the order is not Python's), `{"pairs": [[k, v], ...]}` (`!!omap` and `!!pairs`), and
`{"recursive": null}` for an alias of a node still being built: a list, dict or set met again while
it is being walked depth first, as the Rust constructor builds it. A list, dict or set met again
once walked is written again in full.
"""

import base64
import contextlib
import datetime
import importlib.util
import json
import random
import sys
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import yaml
import yaml._yaml
from yaml.nodes import Node

OUTPUT = Path(__file__).with_name("pyyaml_libyaml.json")

Case = tuple[str, str]

# ---------------------------------------------------------------- the corpus

# Each form is a whole document; the case is named by the form. Learners' forms first.
IMPLICIT: list[str] = [
    # what learners type
    "18:30",
    "no",
    "0755",
    "1.10",
    "~",
    "2026-12-01",
    "2026-12-01T15:30:12-03:00",
    "2026-12-01 10:00:00.1234567Z",
    "1e5",
    ".NaN",
    "+12_345",
    "0b101",
    "-0x1F",
    "190:20:30.15",
    # null
    "null",
    "Null",
    "NULL",
    "nULL",
    "nil",
    "None",
    "~~",
    # bool
    "yes",
    "Yes",
    "YES",
    "yEs",
    "No",
    "NO",
    "true",
    "True",
    "TRUE",
    "tRUE",
    "false",
    "False",
    "FALSE",
    "on",
    "On",
    "ON",
    "off",
    "Off",
    "OFF",
    "y",
    "Y",
    "n",
    "N",
    "yes please",
    # int
    "0",
    "-0",
    "+0",
    "00",
    "-0755",
    "0_7",
    "08",
    "0_",
    "0b",
    "0b2",
    "-0b101",
    "+0b1_0",
    "0x1F",
    "0x1f",
    "0X1F",
    "0xG",
    "0x_1_F",
    "0o17",
    "12",
    "-12",
    "1_000",
    "1__0",
    "_1",
    "12abc",
    "190:20:30",
    "-18:30",
    "+1:00",
    "1:60",
    "1:5",
    "01:30",
    "0:30",
    "1:3:5:7",
    "1:30:",
    "1_0:3_0",
    "12e3",
    "9223372036854775807",
    "9223372036854775808",
    "-9223372036854775809",
    "1" + "0" * 30,
    "1" + ":59" * 120,
    "0x" + "F" * 64,
    "0x" + "f" * 2000,
    "-0b" + "1" * 300,
    "0" + "7" * 1500,
    "1" * 4300,
    "\uff11\uff12",
    "\u0663",
    # float
    "1.",
    ".5",
    "-.5",
    "+.5",
    "-1.5",
    "1.5e+3",
    "1.5E-3",
    "1.5e3",
    "1.0e5",
    "1.0e-5",
    "1_000.5_",
    "1_2.3_4",
    "1.2.3",
    ".",
    "._",
    "-.",
    "1.0e+400",
    "-1.0e+400",
    "1.0e-400",
    "1e400",
    "0.1",
    "0.0001",
    "0.00001",
    "100000000000000000.0",
    "1.0e+16",
    "1234567890123456789.5",
    "3.141592653589793238",
    "-0.0",
    "0.0",
    "1.0e+30",
    "-1:30.5",
    "1:30.",
    "1:30.5e+1",
    ".inf",
    "-.inf",
    "+.inf",
    ".Inf",
    "+.INF",
    ".iNF",
    ".nan",
    ".NAN",
    "-.nan",
    "+.nan",
    "nan",
    "inf",
    "NaN",
    # timestamp
    "2026-12-1",
    "2026-1-1 10:00:00",
    "2026-12-01t10:00:00",
    "2026-12-01 10:00:00",
    "2026-12-01  10:00:00 Z",
    "2026-12-01 10:00:00 +05",
    "2026-12-01 10:00:00+05:30",
    "2026-12-01T10:00:00-00:00",
    "2026-12-01T10:00:00+00:00",
    "2026-12-01T10:00:00-03:30",
    "2026-12-01 10:00:00.",
    "2026-12-01 10:00:00.5",
    "2026-12-01 10:00:00.000001",
    "2026-12-01T10:00:00.0000001",
    "2026-12-01 1:00:00",
    "2026-12-01 10:00:00 +5:30",
    "2026-12-01T10:00:00+05:60",
    "2026-12-01T10:00:00+23:59",
    "2026-12-01T10:00:00-23:59",
    "2026-12-01T10:00:00Z ",
    "2026-12-01T10:00",
    "2026-12-01T10:00:00ZZ",
    "0001-01-01",
    "9999-12-31T23:59:59.999999Z",
    "2024-02-29",
    "2026-12-01T10:00:00.123456789+01:00",
    # merge, value and the rest
    "<<",
    "<",
    "=",
    "==",
    "hello",
    "Hello world",
    "a#b",
    "a #b",
    "\u00e9t\u00e9",
    "\U0001f600",
    "- -",
    "x: ",
]

STYLES: list[Case] = [
    # single-quoted
    ("single quote doubled", "'it''s'"),
    ("single backslash is literal", "'a\\nb'"),
    ("single folded", "'line1\n  line2'"),
    ("single empty line", "'a\n\n  b'"),
    ("single empty", "''"),
    ("single keeps edge spaces", "' a b '"),
    ("single hash", "'#not a comment'"),
    ("single trailing spaces before break", "'a   \n  b'"),
    ("single implicit-looking", "['12', 'yes', '~', '2026-12-01', '<<', '=']"),
    # double-quoted
    (
        "double escapes",
        '"\\0|\\a|\\b|\\t|\\\t|\\n|\\v|\\f|\\r|\\e|\\ |\\"|\\/|\\\\|\\N|\\_|\\L|\\P"',
    ),
    ("double hex and unicode escapes", '"\\x41\\u00e9\\U0001F600\\x7f\\x80\\xff"'),
    ("double escaped line break", '"a\\\n  b"'),
    ("double escaped line break after space", '"a \\\n  b"'),
    ("double folded", '"a\n  b"'),
    ("double empty line", '"a\n\n  b"'),
    ("double two empty lines", '"a\n\n\n  b"'),
    ("double raw tab", '"x\ty"'),
    ("double empty", '""'),
    ("double implicit-looking", '["12", "yes", "~", "", "<<"]'),
    ("double quotes and backslashes", '"say \\"hi\\" \\\\ it\'s"'),
    (
        "double unprintable escapes",
        '"\\u200b|\\u00a0|\\U000e0001|\\ud7ff|\\U0010ffff|\\ue000|\\u0378"',
    ),
    ("double surrogate escape", '"\\ud800"'),
    ("double escape past unicode", '"\\U00110000"'),
    ("double unknown escape", '"\\q"'),
    ("double short hex", '"\\x4"'),
    ("double bad hex", '"\\xZZ"'),
    ("double unclosed", '"abc'),
    ("single unclosed", "'abc"),
    ("double document marker inside", '"a\n---\nb"'),
    # plain
    ("plain multi-line", "a: x\n  y\n\n  z"),
    ("plain multi-line top", "x\ny\n\nz"),
    ("plain trailing spaces", "a: x   "),
    ("plain with colon", "a: b:c"),
    ("plain with colon space", "a: b: c"),
    ("plain url", "a: http://example.com/x?y=1#z"),
    ("plain comment", "a: 1 # comment"),
    ("plain hash inside", "a: x#y"),
    ("plain indicators", "a: -x ?y :z"),
    ("plain starting with indicator", "a: %x"),
    ("plain backtick", "`x"),
    ("plain at sign", "@x"),
    # block scalars
    ("literal", "a: |\n  x\n  y\n"),
    ("literal strip", "a: |-\n  x\n  y\n\n"),
    ("literal keep", "a: |+\n  x\n  y\n\n"),
    ("literal clip blank lines", "a: |\n  x\n\n\n"),
    ("literal leading blank lines", "a: |\n\n  x\n"),
    ("literal more indented", "a: |\n  x\n    y\n  z\n"),
    ("literal explicit indent", "a: |2\n   x\n  y\n"),
    ("literal explicit indent strip", "a: |1-\n  x\n"),
    ("literal indent zero", "a: |0\n  x\n"),
    ("literal bad header", "a: |x\n  y\n"),
    ("literal empty", "a: |\nb: 1"),
    ("literal at end without newline", "a: |\n  x"),
    ("literal less indented line", "a: |\n    x\n  y\n"),
    ("literal top", "|\n x\n"),
    ("literal comment line", "a: |\n  # not a comment\n"),
    ("folded", "a: >\n  x\n  y\n\n  z\n"),
    ("folded strip", "a: >-\n  x\n  y\n"),
    ("folded keep", "a: >+\n  x\n\n"),
    ("folded more indented", "a: >\n  x\n    y\n  z\n"),
    ("folded explicit indent", "a: >2\n   x\n  y\n"),
    ("folded tab start", "a: >\n  x\n  \ty\n  z\n"),
    # flow
    ("flow sequence", "[a, b, c]"),
    ("flow empty", "[[], {}]"),
    ("flow nested", "[a, [b, c], {d: e}]"),
    ("flow mapping", "{a: 1, b: [2, 3]}"),
    ("flow pairs in sequence", "[a: 1, b: 2]"),
    ("flow key without value", "{a, b: 2}"),
    ("flow explicit key", "[? a : b]"),
    ("flow empty value", "{a: }"),
    ("flow empty key", "{: x}"),
    ("flow trailing comma", "[a, ]"),
    ("flow mapping trailing comma", "{a: 1, }"),
    ("flow multi-line", "[\n  a,\n  b\n]"),
    ("flow json-like", '{"a":1, "b":[true,null]}'),
    ("flow adjacent colon", "{a:1}"),
    ("flow adjacent colon in sequence", "[a:1]"),
    ("flow quoted key adjacent", '["a":1]'),
    ("flow double comma", "[a,,b]"),
    ("flow lone comma", "[,]"),
    ("flow unclosed", "[a, b"),
    ("flow mapping unclosed", "{a: 1"),
    ("flow closed twice", "[a]]"),
    ("flow mapping closed twice", "{a: 1}}"),
    ("flow plain with spaces", "[a b, c  d]"),
    ("flow in block", "a: [1, 2]\nb: {c: 3}"),
    # block collections
    ("block sequence", "- a\n- b"),
    ("block nested sequence", "-\n  - x\n  - y\n- z"),
    ("block compact nested sequence", "- - x\n  - y"),
    ("block sequence of mappings", "- a: 1\n  b: 2\n- c: 3"),
    ("block indentless sequence", "key:\n- a\n- b\nother: 1"),
    ("block nested mapping", "a:\n  b:\n    c: 1\n  d: 2"),
    ("block empty value", "a:\nb: 1"),
    ("block bad indentation", "a:\n  b: 1\n c: 2"),
    ("block sequence then mapping", "- a\nb: 1"),
    ("block mapping then sequence", "a: 1\n- b"),
    ("block flow unclosed in sequence", "- [a\n- b"),
    ("block over-indented key", "a: 1\n  b: 2"),
    ("block comments", "# head\na: 1 # one\n# middle\nb: 2\n# tail"),
    ("block long simple key", "k" * 1025 + ": v"),
    ("block simple key at limit", "k" * 1024 + ": v"),
    ("block multi-line simple key", "a\nb: 1"),
    # a learner's front matter
    (
        "a session note",
        "type: session\nstarted: 2026-12-01T15:30:12-03:00\nduration: 18:30\nlevel: B1\n"
        'topics: [travel, food]\nmistakes:\n  - {kind: grammar, text: "I have went"}\n'
        "  - kind: vocabulary\n    text: 'it''s'\nnotes: pending\nscore: 0755\nratio: 1.10\n",
    ),
]

ANCHORS: list[Case] = [
    ("alias of a scalar", "a: &x 1\nb: *x"),
    ("alias in flow", "[&x 1, *x, *x]"),
    ("alias of a mapping", "a: &m {x: 1}\nb: *m"),
    ("alias of a sequence", "a: &s [1, 2]\nb: *s\nc: [*s, *s]"),
    ("alias as key", "a: &k key\n*k : value"),
    ("alias as explicit key", "a: &k key\n? *k\n: value"),
    ("anchor on an empty value", "a: &x\nb: *x"),
    ("anchor with tag", "a: &x !!str 12\nb: *x"),
    ("tag then anchor", "a: !!str &x 12\nb: *x"),
    ("anchor names", "[&a-b_C9 1, *a-b_C9]"),
    ("anchor non-ascii", "&\u00e9 1"),
    ("anchor alone", "&"),
    ("alias alone", "*"),
    ("alias with tag", "a: &x 1\nb: !!str *x"),
    ("anchor on alias", "a: &x 1\nb: &y *x"),
    ("undefined alias", "a: *x"),
    ("undefined alias in flow", "[1, *missing]"),
    ("alias before anchor", "a: *x\nb: &x 1"),
    ("duplicate anchor", "a: &x 1\nb: &x 2"),
    ("duplicate anchor on collections", "- &x [1]\n- &x {a: 1}"),
    ("undefined alias before a syntax error", "a: *x\nb: ["),
    ("duplicate anchor before a syntax error", "a: &x 1\nb: &x 2\nc: ]"),
    ("sequence holding itself", "&a [*a]"),
    ("sequence holding itself twice", "&a [*a, 1, *a]"),
    ("mapping holding itself", "&a {b: *a}"),
    ("nested holding the root", "&a {b: &c [*a, *c]}"),
    ("mapping key holding itself", "&a {*a : 1}"),
    ("sequence key holding the root", "&a [{*a : 1}]"),
    ("set holding itself", "&a !!set {? *a}"),
    ("omap holding itself", "&a !!omap [{k: *a}]"),
    ("pairs holding itself as key", "&a !!pairs [{*a : 1}]"),
    # merges
    ("merge one mapping", "base: &b {x: 1, y: 2}\nd:\n  <<: *b\n  y: 3"),
    ("merge explicit key wins before", "base: &b {x: 1}\nd: {x: 0, <<: *b}"),
    ("merge list", "a: &a {x: 1, y: 1}\nb: &b {y: 2, z: 2}\nc: {<<: [*a, *b]}"),
    ("merge list reversed", "a: &a {x: 1, y: 1}\nb: &b {y: 2, z: 2}\nc: {<<: [*b, *a]}"),
    ("merge inline mapping", "d: {<<: {x: 1}, y: 2}"),
    ("merge nested", "a: &a {x: 1}\nb: &b {<<: *a, y: 2}\nc: {<<: *b, z: 3}"),
    ("merge twice", "d: {<<: {a: 1}, <<: {a: 2, b: 2}}"),
    ("merge empty mapping", "d: {<<: {}, a: 1}"),
    ("merge empty list", "d: {<<: [], a: 1}"),
    ("merge alias of a list", "l: &l [{a: 1}, {b: 2}]\nd: {<<: *l}"),
    ("merge scalar", "d: {<<: 5}"),
    ("merge null", "d: {<<: }"),
    ("merge list with a scalar", "a: &a {x: 1}\nd: {<<: [*a, 1]}"),
    ("merge list with a list", "d: {<<: [[a]]}"),
    ("merge quoted is a key", "d: {'<<': {a: 1}}"),
    ("merge in a sequence item", "a: &a {x: 1}\nl:\n  - <<: *a\n    y: 2"),
    ("merge explicit tag", "d: {!!merge x: {a: 1}, b: 2}"),
    ("merge into a set", "s: !!set {<<: {a: 1}, b}"),
    ("merge itself", "&a {<<: *a}"),
    ("merge itself after a key", "&a {x: 1, <<: *a}"),
    ("merge the mapping being built", "&a {b: 1, c: {<<: *a}}"),
    ("merge keys keep the first key", "d: {<<: {1: x}, 1.0: y, true: z}"),
    ("merge as a value", "a: <<"),
    ("merge key in a top-level scalar", "<<"),
    # the value key
    ("value key", "d: {=: x, a: 1}"),
    ("value as a value", "d: ="),
    ("value key in str", "!!str {=: x, a: 1}"),
    ("value key in int", "!!int {=: 0x10}"),
    ("value key in null", "!!null {=: x}"),
    ("value key in binary", "!!binary {=: aGk=}"),
    ("value key nested", "!!str {=: {=: x}}"),
    ("value key holding a sequence", "!!str {=: [a]}"),
    ("value key quoted", "!!str {'=': x}"),
]

KEYS: list[Case] = [
    ("duplicate key", "a: 1\na: 2"),
    ("duplicate key keeps its place", "a: 1\nb: 2\na: 3"),
    ("duplicate key in flow", "{a: 1, b: 2, a: 3}"),
    ("int float and bool keys", "1: a\n1.0: b\ntrue: c"),
    ("float key first", "1.0: a\n1: b"),
    ("bool key first", "true: a\n1: b"),
    ("zero keys", "0: a\nfalse: b\n0.0: c\n-0.0: d\n0b0: e\n-0: f"),
    ("string and int keys differ", "'1': a\n1: b"),
    ("null keys", "~: a\nnull: b\n? \n: c"),
    ("empty implicit key", "~: a\n: c"),
    ("infinite keys", ".inf: a\n.Inf: b\n!!float inf: c"),
    ("shared nan keys", "{.nan: 1, .nan: 2}"),
    ("shared nan keys explicit", "{.nan: 1, !!float .NaN: 2, !!float -.nan: 3}"),
    ("fresh nan keys", "{!!float nan: 1, !!float nan: 2}"),
    ("big int and float keys", "9007199254740993: a\n9007199254740992.0: b"),
    ("equal big int and float keys", "9007199254740992: a\n9007199254740992.0: b"),
    ("date keys", "2026-12-01: a\n2026-12-01: b"),
    ("date and datetime keys", "2026-12-01: a\n2026-12-01 00:00:00: b"),
    ("aware datetime keys at one instant", "2026-12-01T10:00:00Z: a\n2026-12-01T07:00:00-03:00: b"),
    ("naive and aware datetime keys", "2026-12-01T10:00:00: a\n2026-12-01T10:00:00Z: b"),
    ("binary keys", "? !!binary aGk=\n: a\n? !!binary aGk=\n: b"),
    ("binary and str keys", "? !!binary aGk=\n: a\nhi: b"),
    ("complex scalar key", "? a\n: b"),
    ("complex literal key", "? |\n  multi\n: v"),
    ("complex key without value", "? a\n? b\n: c"),
    ("sequence key", "? [a, b]\n: 1"),
    ("flow sequence key", "[a, b]: 1"),
    ("mapping key", "? {a: 1}\n: x"),
    ("flow mapping key", "{[a]: 1}"),
    ("set key", "? !!set {a}\n: x"),
    ("omap key", "? !!omap [{a: 1}]\n: x"),
    ("date key", "? 2026-12-01\n: x"),
    ("empty explicit key", "? \n: x"),
    (
        "keys of every kind",
        "{~: a, true: b, 2: c, 2.5: d, s: e, 2026-12-01: f, 2026-12-01 10:00:00Z: g}",
    ),
    ("unhashable key after a value", "a: 1\n[b]: 2"),
]

LINE_ENDS: list[Case] = [
    ("crlf", "a: 1\r\nb: |\r\n  x\r\n  y\r\nc: 'p\r\n  q'\r\n"),
    ("cr only", 'a: 1\rb: |\r  x\r  y\rc: "p\r  q"\r'),
    ("mixed line ends", "a: 1\r\nb: 2\rc: 3\nd: 4"),
    ("crlf folded", "a: >\r\n  x\r\n  y\r\n\r\n  z\r\n"),
    ("crlf plain multi-line", "a: x\r\n  y\r\n"),
    ("crlf error marks", "a: 1\r\nb: 2\r\nc: ["),
    ("cr error marks", "a: 1\rb: 2\rc: ["),
    ("lone cr at end", "a: 1\r"),
    ("cr inside double quotes", '"a\rb"'),
    ("crlf inside single quotes", "'a\r\n\r\n  b'"),
    # tabs
    ("tab after colon", "a:\tb"),
    ("tab inside plain", "a: b\tc"),
    ("tab trailing", "a: b\t"),
    ("tab before comment", "a: b\t# c"),
    ("tab indentation", "\ta: 1"),
    ("tab indentation nested", "a:\n\tb: 1"),
    ("tab in block scalar indentation", "a: |\n\tx"),
    ("tab in block scalar content", "a: |\n  x\t\n  \ty\n"),
    ("tab after dash", "-\tx"),
    ("tab after dash and space", "- \tx"),
    ("tab in flow", "[a,\tb]"),
    ("tab in flow mapping", "{a:\t1}"),
    ("tab in single quotes", "a: 'x\t'"),
    ("tab after question mark", "? \ta\n: b"),
    ("tab before value on next line", "a:\n  \tb"),
    ("tab only line", "a: 1\n\t\nb: 2"),
    # byte order marks
    ("bom at start", "\ufeffa: 1"),
    ("two boms at start", "\ufeff\ufeffa: 1"),
    ("bom alone", "\ufeff"),
    ("bom before document start", "\ufeff---\na: 1"),
    ("bom after document start", "---\n\ufeffa: 1"),
    ("bom at a line start", "a: 1\n\ufeffb: 2"),
    ("bom inside plain", "a: x\ufeffy"),
    ("bom starting a value", "a: \ufeffb"),
    ("bom inside double quotes", 'a: "x\ufeffy"'),
    ("bom before a comment", "\ufeff# c\na: 1"),
    ("bom before a directive", "\ufeff%YAML 1.1\n---\na: 1"),
    ("bom inside a key", "a\ufeffb: 1"),
    ("bom then an error", "\ufeffa: ["),
    ("bom in a sequence item", "- \ufeff\n- x"),
]

TAGS: list[Case] = [
    ("str tag", "!!str 12"),
    ("str tag on a quoted value", '!!str "yes"'),
    ("int tag", '!!int "12"'),
    ("float tag on an int", "!!float 12"),
    ("bool tag", "[!!bool YES, !!bool On, !!bool 'false']"),
    ("null tag", "[!!null x, !!null '']"),
    ("seq and map tags", "a: !!seq [1]\nb: !!map {c: 1}"),
    ("str tag on a sequence", "!!str [a]"),
    ("int tag on a mapping", "!!int {a: 1}"),
    ("seq tag on a scalar", "!!seq a"),
    ("map tag on a sequence", "!!map [a]"),
    ("null tag on a sequence", "!!null [a]"),
    ("non-specific tag", "[! 12, ! '12', ! yes, ! [1], ! {a: 1}]"),
    ("verbatim tag", "!<tag:yaml.org,2002:int> 5"),
    ("verbatim local tag", "!<!foo> x"),
    ("tag directive", "%TAG ! tag:yaml.org,2002:\n---\n!int 5"),
    ("named tag directive", "%TAG !e! tag:example.com,2000:\n---\n!e!foo x"),
    ("undefined tag handle", "!e!foo x"),
    ("duplicate tag directive", "%TAG !e! a:\n%TAG !e! b:\n---\nx"),
    ("local tag", "!foo x"),
    ("local tag on a sequence", "!foo [x]"),
    ("local tag with a quote", "!foo'bar x"),
    ("tag with escapes", "!foo%21 x"),
    ("tag with utf-8 escapes", "!%C3%A9 x"),
    ("tag with a bad escape", "!%ZZ x"),
    ("tag with a broken utf-8 escape", "!%C3 x"),
    ("unknown yaml tag", "!!foo x"),
    ("python object", "!!python/object:os.system x"),
    ("python object apply", "!!python/object/apply:os.system [ls]"),
    ("python name", "!!python/name:os.system ''"),
    ("python tuple", "!!python/tuple [1, 2]"),
    ("python str", "!!python/str x"),
    ("python unicode", "!!python/unicode x"),
    ("python bytes", "!!python/bytes aGk="),
    ("python none", "!!python/none ''"),
    ("python module", "!!python/module:os ''"),
    ("python in a mapping", "a: 1\nb: !!python/object:collections.OrderedDict {}"),
    ("timestamp tag on a date", "!!timestamp 2026-1-5"),
    ("timestamp tag with a trailing newline", '!!timestamp "2026-12-01\\n"'),
    ("timestamp tag with spaces", "!!timestamp 2026-12-01 \t 10:00:00 \t Z"),
    ("timestamp tag on a quoted value", "!!timestamp '2026-12-01T10:00:00+01'"),
    # binary
    ("binary", "!!binary aGVsbG8gd29ybGQ="),
    ("binary block", "!!binary |\n  aGVs\n  bG8g\n  d29y\n  bGQ=\n"),
    ("binary no padding", "!!binary aGk"),
    ("binary one character", "!!binary a"),
    ("binary noise", '!!binary "!!!"'),
    ("binary noise around", '!!binary "a G!k="'),
    ("binary non-ascii", "!!binary \u00e9"),
    ("binary after padding", "!!binary aGk=aGk="),
    ("binary empty", '!!binary ""'),
    (
        "binary quotes and escapes",
        "!!binary " + base64.b64encode(b'it\'s "q" \\ \n\t\r\x00\x7f\x80\xff').decode(),
    ),
    ("binary with a quote only", "!!binary aXQncw=="),
    ("binary with a double quote", "!!binary IiI="),
    # set, omap, pairs
    ("set", "!!set {a, b, a}"),
    ("set of one", "!!set {a: 1}"),
    ("empty set", "!!set {}"),
    ("set of equal numbers", "!!set {1, 1.0, true}"),
    ("set of equal numbers float first", "!!set {1.0, 1}"),
    ("set of shared nans", "!!set {.nan, .nan}"),
    ("set of fresh nans", "!!set {!!float nan, !!float nan}"),
    ("set in a list", "[!!set {}, !!set {x}]"),
    ("set block", "--- !!set\n? a\n? b\n"),
    ("set with an unhashable key", "!!set {? [a]}"),
    ("set on a sequence", "!!set [a]"),
    ("omap", "!!omap [{a: 1}, {b: 2}, {a: 3}]"),
    ("omap block", "--- !!omap\n- a: 1\n- b: [2]\n"),
    ("omap empty", "!!omap []"),
    ("omap with a sequence key", "!!omap [{[a]: 1}]"),
    ("omap on a mapping", "!!omap {a: 1}"),
    ("omap on a scalar", "!!omap a"),
    ("omap with a scalar item", "!!omap [a]"),
    ("omap with a two-item mapping", "!!omap [{a: 1, b: 2}]"),
    ("omap with an empty mapping", "!!omap [{}]"),
    ("pairs", "!!pairs [{a: 1}, {a: 2}]"),
    ("pairs empty", "!!pairs []"),
    ("pairs on a mapping", "!!pairs {a: 1}"),
    ("pairs with a two-item mapping", "!!pairs [{a: 1, b: 2}]"),
    ("pairs in a list", "[!!pairs [{a: !!binary aGk=}], !!omap [{2026-12-01: x}]]"),
]

ESCAPES: list[Case] = [
    # the brief's
    ("day out of range", "2026-02-30"),
    ("month out of range", "2026-13-01"),
    ("bool maybe", "!!bool maybe"),
    ("int empty", "!!int ''"),
    ("timestamp x", "!!timestamp x"),
    ("float x", "!!float x"),
    ("int 0x", "!!int 0x"),
    ("5000 digits", "1" * 5000),
    # more of them
    ("4301 digits", "1" * 4301),
    ("negative 5000 digits", "-" + "9" * 5000),
    ("5000 digits with underscores", "1_" * 4400 + "1"),
    ("5000 digits base 60", "1" * 5000 + ":30"),
    ("binary prefix only", "0b_"),
    ("hex prefix only", "0x_"),
    ("negative hex prefix only", "-0x_"),
    ("month zero", "2026-00-10"),
    ("day zero", "2026-12-00"),
    ("year zero", "0000-01-01"),
    ("leap day", "2026-02-29"),
    ("hour 24", "2026-12-01T24:00:00"),
    ("minute 60", "2026-12-01T23:60:00"),
    ("second 60", "2026-12-01T23:59:60"),
    ("offset 24 hours", "2026-12-01T10:00:00+24:00"),
    ("offset minus 24 hours 30", "2026-12-01T10:00:00-24:30"),
    ("offset 99", "2026-12-01T10:00:00+99"),
    ("bool empty", "!!bool ''"),
    ("bool y", "!!bool y"),
    ("bool with a quote", '!!bool "it\'s"'),
    ("bool with a newline", '!!bool "yes\\n"'),
    ("int sign only", "!!int '-'"),
    ("int plus only", "!!int '+'"),
    ("int octal prefix 0o", "!!int 0o19"),
    ("int capital b", "!!int 0B101"),
    ("int capital x", "!!int 0X1F"),
    ("int empty base 60 part", "!!int 1::30"),
    ("int x", "!!int x"),
    ("int binary 2", "!!int 0b2"),
    ("float empty", "!!float ''"),
    ("float colon", "!!float :"),
    ("float point", "!!float ."),
    ("float lowered", "!!float -X_Y"),
    ("float hex", "!!float 0x10"),
    ("float spaces kept", "!!float ' x '"),
    ("timestamp empty", "!!timestamp ''"),
    ("timestamp on a mapping with a value key", "!!timestamp {=: 2026-12-01}"),
    ("timestamp tag on the line above", "a: !!timestamp\n  nope"),
    ("escape in a sequence", "- 1\n- 2\n- !!int x"),
    ("escape as a key", "a: 1\n!!int x: 2"),
    ("escape in a merged mapping", "a: &a {x: !!float y}\nb: {<<: *a}"),
    ("escape in a set", "!!set {!!int x}"),
    ("escape in an omap", "!!omap [{a: !!bool maybe}]"),
    ("escape on line 3 of a block", "a:\n  b:\n    c: 2026-02-30"),
    ("escape after crlf lines", "a: 1\r\nb: 2\r\nc: !!int x"),
    ("escape after nel lines", "a: 1\x85b: 2\x85c: !!int x"),
    ("escape after a syntax error", "a: !!int x\nb: ["),
]

# Explicitly tagged values that load, where Python's `int()` and `float()` decide.
CONVERSIONS: list[Case] = [
    ("int with spaces", "!!int ' 12 '"),
    ("int octal prefix 0o", "!!int 0o17"),
    ("int hex prefix twice", "!!int 0x0x1F"),
    ("int binary prefix twice", "!!int 0b0b101"),
    ("int signed hex digits", "!!int 0x-1"),
    ("int two signs", "!!int --1"),
    ("int plus then minus", "!!int +-1"),
    ("int hex with a space", "!!int '0x 1F'"),
    ("int base 60 with a sign inside", "!!int 1:-30"),
    ("int base 60 with spaces", "!!int '1: 30'"),
    ("int base 60 wide parts", "!!int 1:90:100"),
    ("int base 60 from zero", "!!int 0:30"),
    ("int octal", "!!int 017"),
    ("int underscores", "!!int 1_2_3"),
    ("int big hex", "!!int 0x" + "ABCDEF" * 50),
    ("float with spaces", "!!float ' 1.5 '"),
    ("float exponent", "!!float 1e5"),
    ("float infinity words", "[!!float inf, !!float -Infinity, !!float +INF]"),
    ("float nan words", "[!!float nan, !!float NaN, !!float -nan]"),
    ("float dot words", "[!!float .inf, !!float -.Inf, !!float .NaN, !!float -.nan]"),
    ("float base 60", "!!float 1:30"),
    ("float base 60 with an exponent", "!!float 1:1e1"),
    ("float underscores", "!!float 1_000.5"),
    ("float huge", "!!float 1e400"),
    ("float huge digits", "!!float " + "9" * 400),
    ("float tiny", "!!float 1e-400"),
    ("float negative zero", "!!float -0"),
    ("float integer", "!!float 7"),
    (
        "float shortest repr",
        "[!!float 0.1, !!float 0.30000000000000004, !!float 1e22, !!float 1e-7]",
    ),
]

CONTROL: list[Case] = [
    *(
        (f"raw U+{code:04X}", f"a: x{chr(code)}y")
        for code in [
            0x00,
            0x01,
            0x07,
            0x08,
            0x0B,
            0x0C,
            0x0E,
            0x1B,
            0x1C,
            0x1D,
            0x1E,
            0x1F,
            0x7F,
            0x80,
            0x9F,
            0xFFFE,
            0xFFFF,
        ]
    ),
    ("control in a comment", "a: 1 # \x01"),
    ("control in single quotes", "a: 'x\x01'"),
    ("control in double quotes", 'a: "x\x1b"'),
    ("control at the start", "\x01a: 1"),
    ("control after a bom", "\ufeff\x01"),
    ("control at the end", "a: 1\n\x7f"),
    ("control alone", "\x00"),
    ("control on line 3", "a: 1\nb: 2\nc: \x0c"),
    ("control after a syntax error", "a: [\n\x01"),
    ("controls through escapes", '"\\x00\\x01\\x07\\x1b\\x7f\\x80\\x9f\\uFFFE\\uFFFF"'),
    ("allowed edges", '"\xa0\ud7ff\ue000\ufffd\U00010000\U0010ffff"'),
]

# Review Focus 5: the line breaks Python's `splitlines` and YAML 1.1 see, inside values.
LINE_BREAKS: list[Case] = [
    *(
        (f"{name} in a plain value", f"a: x{char}y")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in a continued plain value", f"a: x{char} y")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in single quotes", f"a: 'x{char}y'")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in double quotes", f'a: "x{char}y"')
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} twice in double quotes", f'a: "x{char}{char}y"')
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in a literal", f"a: |\n  x{char}  y\n")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in a folded scalar", f"a: >\n  x{char}  y\n  z\n")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} ending a comment", f"a: 1 # c{char}b: 2")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} ending every line", f"a: 1{char}b: [2,{char} 3]{char}")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} then an error", f"a: 1{char}b: 2{char}c: [")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    *(
        (f"{name} in a key", f"'k{char}ey': 1")
        for name, char in [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]
    ),
    ("python breaks through escapes", '"a\\vb\\fc\\x1cd\\x1de\\x1ef\\Ng\\Lh\\Pi"'),
    ("python breaks through escapes in a key", '{"k\\x1c\\v": "v\\x1e\\f"}'),
    ("vertical tab raw", "a: x\x0by"),
    ("form feed raw", "a: x\x0cy"),
    ("file separator raw", "a: x\x1cy"),
]

DOCUMENTS: list[Case] = [
    ("empty", ""),
    ("only a comment", "# nothing"),
    ("only spaces and breaks", "  \n\n  "),
    ("document start only", "---"),
    ("document start and end", "--- \n..."),
    ("document end only", "..."),
    ("explicit document", "---\na: 1\n...\n"),
    ("scalar on the start line", "--- 1\n..."),
    ("folded on the start line", "--- >\n  folded\n  text\n"),
    ("document end then comment", "a: 1\n...\n# trailing"),
    ("yaml directive", "%YAML 1.1\n--- x"),
    ("yaml 1.2 directive", "%YAML 1.2\n---\nx"),
    ("yaml 1.3 directive", "%YAML 1.3\n--- x"),
    ("yaml 1.0 directive", "%YAML 1.0\n--- x"),
    ("yaml 2.0 directive", "%YAML 2.0\n---\nx"),
    ("duplicate yaml directive", "%YAML 1.1\n%YAML 1.1\n--- x"),
    ("unknown directive", "%FOO bar\n--- x"),
    ("directive without document start", "%YAML 1.1\nx"),
    ("two documents", "a\n---\nb"),
    ("two explicit documents", "---\na: 1\n---\nb: 2"),
    ("an empty second document", "---\na: 1\n---\n"),
    ("two empty documents", "---\n---"),
    ("document after an end marker", "a: 1\n...\nb"),
    ("second document broken", "a\n---\nb: ["),
    ("second document a stray end", "a: 1\n...\n]"),
    ("stray flow end", "]"),
    ("stray document end inside", "a: [1,\n...\n]"),
    ("non-ascii before an error", '\u00fc: \u00e9\nb: "abc'),
    ("astral before an error", "\U0001f600: ["),
    ("empty value at the very end", "a: 1\nb:"),
    ("error with a long line", "a: " + "x" * 300 + "\nb: c: d"),
    ("a large document", "\n".join(f"key{i}: [{i}, {i}.5, v{i}]" for i in range(300))),
    ("nesting 20 deep", "[" * 20 + "x" + "]" * 20),
    (
        "nesting 20 deep in block",
        "".join("  " * i + f"k{i}:\n" for i in range(20)) + "  " * 20 + "v",
    ),
]

# Python's `str()` and `repr()` worth a case of their own: they are compared for every value.
PRINTED: list[Case] = [
    ("strings and quotes", '["it\'s", \'say "hi"\', "both \' and \\"", \'\\\', "\\\\"]'),
    (
        "unprintable in a list",
        '["\\x00\\t\\n\\r\\x7f\\x85\\xa0\\u2028\\u200b\\U0001f600\\U000e0001"]',
    ),
    ("mapping of every scalar", "{a: ~, b: true, c: 12, d: 1.5, e: s, f: 2026-12-01}"),
    (
        "datetimes in a list",
        "[2026-12-01 10:00:00, 2026-12-01T10:00:00Z, 2026-12-01T10:00:00+02:00,"
        " 2026-12-01T10:00:00-03:00, 2026-12-01T10:00:00.5+05:30, 2026-12-01T10:00:00-00:30,"
        " 2026-12-01 10:00:05, 2026-12-01 00:00:00.000007, 2026-12-01T10:00:00+05:45]",
    ),
    ("dates in a list", "[2026-12-01, 0001-01-01, 9999-12-31]"),
    ("binary in a list", "[!!binary aGk=, !!binary '', !!binary aXQncw==, !!binary IiI=]"),
    ("floats in a list", "[1.0e+16, 1.0e-5, 0.0001, 1.5e+300, -0.0, .inf, -.inf, .nan]"),
    ("ints in a list", "[0, -0, 0x10, -1:30, " + "9" * 50 + "]"),
    ("mapping keys of every kind", "{~: 1, true: 2, 3: 3, 4.5: 4, s: 5, 2026-12-01: 6}"),
    ("nested collections", "{a: [1, {b: [2, []]}], c: {}}"),
    ("pairs printed as tuples", "!!pairs [{a: 1}, {b: [2]}]"),
    ("omap in a mapping", "{o: !!omap [{a: 1}]}"),
    ("empty set in a list", "[!!set {}]"),
    ("set of one in a mapping", "{s: !!set {x}}"),
]

# Errors raised while constructing: which one Python meets first. `construct_document` builds the
# root, then runs the collections' generators round by round, so a collection's items are built
# only after every item of its parent: breadth first.
ORDER: list[Case] = [
    ("deep escape then shallow escape", "a: [!!int x]\nb: !!bool maybe"),
    ("shallow escape then deep escape", "a: !!bool maybe\nb: [!!int x]"),
    ("deep constructor error then shallow escape", "a: [!foo x]\nb: !!int 0x"),
    ("deep escape then shallow constructor error", "a: [!!int 0x]\nb: !foo x"),
    ("deep unknown tag then shallow unknown tag", "a: [!foo x]\nb: !bar y"),
    ("merge error before an earlier escape", "a: !!int x\n<<: 5"),
    ("merge error before an earlier unknown tag", "a: !foo x\nb: 1\n<<: [1]"),
    ("nested merge error after a shallow escape", "a: {<<: 5}\nb: !!int x"),
    ("unhashable key before its value", "{[a]: !!int x}"),
    ("escaping key before an unhashable key", "{!!int x: 1, [a]: 2}"),
    ("value before a later unhashable key", "{a: !!int x, [b]: 1}"),
    ("omap error after a sibling escape", "[!!omap {a: 1}, !!int x]"),
    ("set error after a sibling escape", "[!!set [a], !!bool maybe]"),
    ("seq tag error after a sibling escape", "[!!seq {a: 1}, !!float x]"),
    ("map tag error after a sibling escape", "[!!map [a], !!int '']"),
    ("depth two before depth three", "- - - !!int x\n  - !!bool maybe\n- [!foo y]"),
    ("first of two escapes at one depth", "[!!int x, !!bool maybe]"),
    ("first of two errors at one depth", "[!foo x, !bar y]"),
    ("set item error before a sibling", "[!!set {!!int x}, !!bool maybe]"),
    ("aliased deep node", "a: &x [!!int x]\nb: *x\nc: !!bool maybe"),
    ("key collection then value", "? [!!int x]\n: !!bool maybe"),
    ("merge source error before the target", "a: &a {x: !!int y}\nb: {<<: *a, z: !!bool maybe}"),
]

RESOLVE_EXTRAS: list[str] = [
    "",
    "a",
    "!",
    "&",
    "*",
    "12\n",
    "yes\n",
    "~\n",
    "2026-12-01\n",
    "<<\n",
    "=\n",
    ".inf\n",
    "0x1F\n",
    "1:30\n",
    "12\n\n",
    " 12",
    "12 ",
    "\n12",
    "2026-12-01 10:00:00\n",
    "1.5\n",
    "null\n",
]

RESOLVE_IMPLICIT: list[tuple[bool, bool]] = [
    (True, False),
    (False, True),
    (False, False),
    (True, True),
]

EQUALITY_ITEMS: list[str] = [
    "1",
    "1.0",
    "true",
    "0x1",
    "'1'",
    "1.5",
    "0",
    "false",
    "-0.0",
    "~",
    "''",
    ".nan",
    "!!float .nan",
    "!!float nan",
    "[.nan]",
    "[.nan]",
    "[!!float nan]",
    "&n [!!float nan]",
    "*n",
    "{a: .nan}",
    "{a: .nan}",
    "[1, 2]",
    "[2, 1]",
    "[1.0, true]",
    "{a: 1, b: 2}",
    "{b: 2.0, a: true}",
    "{a: 1}",
    "{1: a}",
    "{1.0: a}",
    "{true: a}",
    "!!set {a, b}",
    "!!set {b, a}",
    "!!set {1, 2}",
    "!!set {2.0, true}",
    "!!set {}",
    "{}",
    "[]",
    "!!omap [{a: 1}]",
    "!!pairs [{a: 1}]",
    "!!pairs [{a: 1.0}]",
    "[[a, 1]]",
    "[{a: 1}]",
    "2026-12-01",
    "2026-12-01 00:00:00",
    "2026-12-01T10:00:00Z",
    "2026-12-01T07:00:00-03:00",
    "2026-12-01T10:00:00",
    "2026-12-01T10:00:00.000000",
    "!!binary aGk=",
    "hi",
    "9007199254740993",
    "9007199254740992.0",
    "9007199254740992",
    "1" + "0" * 30,
    "1.0e+30",
    "1" + "0" * 400,
    "!!float 1e400",
    ".inf",
    "1:30",
    "90.0",
    "&r [*r]",
    "[[]]",
    "[[[]]]",
    "!!omap []",
    "!!pairs []",
]

EVENT_TEXTS: list[str] = [
    "a: 1",
    '--- !!str &x "q"\n...\n',
    "%YAML 1.1\n--- {a: [b, 'c']}",
    "- !foo x\n- ! y\n- \"z\"\n- !!int 'w'",
    "? a\n: b",
    "&a [*a, *b]",
    "|\n  lit\n",
    "''",
    "a: >-\n  x\n  y\nb: &m {c: ~}",
    "\ufeff\u00e9: \U0001f600\r\nb: [1,\u2028 2]",
    "",
    "---\n---\n",
]


# ---------------------------------------------------------------- the audit's corpus

# Simple keys end at 1024 characters, as libyaml counts them (not bytes): keys of 2- and 4-byte
# characters, in a block mapping, a flow mapping and a flow sequence. Their `str` and `repr` are
# left out to keep the golden small.
SIMPLE_KEYS: list[Case] = [
    (f"n tilde {size} {shape}", text.replace("K", "\u00f1" * size))
    for size in [1024, 1025]
    for shape, text in [("block", "K: 1"), ("flow mapping", "{K: 1}"), ("flow sequence", "[K: 1]")]
] + [
    ("emoji 1024 block", "\U0001f600" * 1024 + ": 1"),
    ("emoji 1025 block", "\U0001f600" * 1025 + ": 1"),
    ("emoji 1022 quoted", '"' + "\U0001f600" * 1022 + '": 1'),
    ("emoji 1023 quoted", '"' + "\U0001f600" * 1023 + '": 1'),
    ("cjk 1023 indented", "a:\n  " + "\u4e2d" * 1023 + ": 1"),
    ("cjk 1026 indented", "a:\n  " + "\u4e2d" * 1026 + ": 1"),
]

MARK_PREFIXES: dict[str, str] = {
    "astral key": "\U0001f600\U0001f600: 1\n",
    "nel": "a: 1\x85",
    "ls": "a: 1\u2028",
    "ps": "a: 1\u2029",
    "bom": "\ufeffa: 1\n",
    "crlf": "a: 1\r\n",
    "cr": "a: 1\r",
    "breaks in quotes": 'a: "x\r\n  y\x85  z\u2028 w"\n',
    "breaks in a literal": "a: |\r\n  x\x85  y\r\n",
    "astral value": "a: \u00e9\U0001f600\u00f1\n",
}
MARK_SUFFIXES: dict[str, str] = {
    "scanner": 'b: "\\q"',
    "parser": "b: [",
    "undefined alias": "b: *x",
    "duplicate anchor": "b: &x 1\nc: &x 2",
    "second document": "---\nc",
    "unknown tag": "b: !foo x",
    "unhashable key": "b: {[1]: 2}",
    "merge": "b: {<<: 1}",
    "escape": "b: !!int x",
    "astral on the line": "b\U0001f600: !foo \U0001f600",
    "reader": "b: \x01",
    "omap": "b: !!omap [\U0001f600]",
    "flow on one line": "b: [\U0001f600, \u00e9\u00e9, *x]",
}
# Every kind of error after a line break or a character past ASCII: marks count characters.
MARKS: list[Case] = [
    (f"{prefix} then {suffix}", MARK_PREFIXES[prefix] + MARK_SUFFIXES[suffix])
    for prefix in MARK_PREFIXES
    for suffix in MARK_SUFFIXES
]

_BINARY_TEXTS = [
    "aGk=x",
    "aGk=aGk=",
    "aG==aGk=",
    "a===",
    "aG=",
    "aG=k",
    "=aGk",
    "====",
    "aGk==",
    "aGk===",
    "aG==",
    "aG===",
    "aGk=a",
    "aGk=aG",
    "aGk=aG==",
    "a=Gk=",
    "aGk=\n",
    "aG\n==",
    "a G k =",
    "aGVsbG8=d29ybGQ=",
    "aGVsbG8gd29ybGQ",
    "QQ",
    "QQ=",
    "QQ==",
    "QQ===",
    "QUI",
    "QUI=",
    "QUJD",
    "-_-_",
    "!@#$",
    "a-b_c",
    "\u00e9",
    "\u00e9\u00e9",
    "a\u00e9",
    "a\u00e9b",
    "a\u00e9\u00e9\U0001f600b",
    "\u00e9a\u00e9",
    "\U0001f600",
    "a\U0001f600\U0001f600",
    "\u00f1 \u00f1",
    "QQ==\u00e9",
]
_FUZZ = random.Random(20261211)  # noqa: S311 (a fixed corpus, not a secret)
_BINARY_TEXTS += [
    "".join(_FUZZ.choice("aGkQ=+/x!- \n") for _ in range(_FUZZ.randint(0, 13))) for _ in range(40)
]
# `!!binary` against Python 3.14's `binascii.a2b_base64`, which no longer stops at padding.
BINARY: list[Case] = [
    (f"{index} {text!r}", "!!binary " + json.dumps(text, ensure_ascii=False))
    for index, text in enumerate(_BINARY_TEXTS)
]

_INTS = [
    "\u0663",
    "\U0001d7cf\U0001d7d0",
    "\u0660\u0663",
    "0x\u0663",
    "1:\u0663",
    "\u0661\u0662\u0663\u0664",
    "\u0663x",
    "\u00a01",
    "1\u3000",
    "\u20031\u2003",
    "\x1c1",
    "1\x1f",
    "\x0b1",
    "1\x0c",
    "\x851",
    "1\u2028",
    " 1 ",
    "\t1\n",
    "1 2",
    "+ 1",
    "-\u0663",
    "0b\u0661",
    "0x\u0663\u0663",
    "0x\U0001d7cf\U0001d7d0",
    "0o\u0667",
    "\u0660x1F",
    "1_\u0663",
    "\u0663:\u0663\u0660",
    "00\u0663",
    "0\u0668",
    "\u2167",
    "\u00b2",
    "\u07c1",
    "\u1811",
    "\u0663" * 4301,
    "1" * 4300 + " ",
    "0x" + "\u0663" * 10,
    "1:30:",
    ":30",
    "1::",
    "0x1F ",
    " 0x1F",
    "-0b1",
    "+0o7",
    "0_",
    "-0",
    "\x7f1",
    "1\x7f",
]
_FLOATS = [
    "\u0663.\u0665",
    "\U0001d7cf\U0001d7d0",
    "\u0661e\u0663",
    "1.e5",
    ".e5",
    "1e",
    "infinity",
    "-iNf",
    "+nan",
    "nan(1)",
    "in f",
    "1\u00a0",
    "\u30001.5",
    "\x1c1.5",
    "1.5\x1f",
    "\x0b1.5\x0c",
    "1:\u0663\u0660",
    "\u0663:\u0663\u0660.\u0665",
    "1e\u0663",
    "0x1p3",
    "1.5e+\u0663",
    "\u0661\u066b\u0665",
    " ",
    "-",
    "+",
    "1e5000",
    "-1e5000",
    "4.9e-324",
    "2.5e-324",
    "2.4e-324",
    "1e-400",
    "1:30:",
    ":30",
    "1.5.",
    "--1.5",
    "+-1.5",
    "-+1.5",
    "1_000.5",
    "\u0661_\u0663",
    "infinityx",
    "infinit",
    "+infinity",
    "-NAN",
    ".5e-3",
    "5.e-3",
    "1e+",
    "e3",
    "1E3",
    "0001.5",
    "1" * 400 + ".5",
    "0." + "0" * 400 + "1",
]
# Python's `int()` and `float()` over digits of other scripts, white space past ASCII, `\x1c` to
# `\x1f` (which they do not strip), and the sexagesimal forms.
NUMBERS: list[Case] = (
    [
        (f"int {index} {text[:12]!r}", "!!int " + json.dumps(text, ensure_ascii=False))
        for index, text in enumerate(_INTS)
    ]
    + [
        (f"float {index} {text[:12]!r}", "!!float " + json.dumps(text, ensure_ascii=False))
        for index, text in enumerate(_FLOATS)
    ]
    + [
        ("implicit base 60 int", "1:00:00:00:00:00"),
        ("implicit base 60 float", "-0:30.5"),
        ("explicit base 60 floats", "[!!float -1:-30, !!float 1:30.5:20, !!float 0.1:0.2]"),
        ("explicit base 60 big", "!!int " + ":".join(["59"] * 400)),
    ]
)

_TIMESTAMPS = [
    "2026-12-01T10:00:00-24:00",
    "2026-12-01T10:00:00+23:60",
    "2026-12-01T10:00:00-23:60",
    "2026-12-01T10:00:00+00:60",
    "2026-12-01T10:00:00+24",
    "2026-12-01T10:00:00-24",
    "2026-12-01T10:00:00+25:00",
    "2026-12-01T10:00:00.12345678901234567890Z",
    "2026-12-01T10:00:00 Z",
    "2026-12-01T10:00:00\tZ",
    "2026-12-01T10:00:00 \t+05:30",
    "2026-02-29",
    "2024-02-30",
    "2026-04-31",
    "2026-06-31",
    "1900-02-29",
    "2000-02-29",
    "2026-01-32",
    "2026-12-99",
    "2026-99-01",
    "2026-02-30T25:00:00",
    "2026-02-30T25:00:00+25:00",
    "2026-13-01T10:00:00Z",
    "2026-12-01T99:99:99",
    "2026-12-01T10:60:61",
    "2026-12-01T10:00:00-00:01",
    "2026-12-01T10:00:00+00:01",
    "2026-12-01T10:00:00+05:45",
    "2026-12-01T00:00:00-14:00",
    "0001-01-01T00:00:00+01:00",
    "9999-12-31T23:59:59-01:00",
    "2026-12-01T10:00:00.000000Z",
    "2026-12-01T10:00:00.9999999Z",
    "2026-12-01 10:00:00 -5",
]
_TAGGED_TIMESTAMPS = [
    "2026-12-01T10:00:00Z\n",
    "2026-12-01\n\n",
    "2026-12-01\r\n",
    "2026-12-01 ",
    " 2026-12-01",
    "2026-12-01T10:00:00\n",
    "2026-1-1T1:00:00",
    "2026-12-01\u2028",
    "2026-12-01\x85",
    "\u0662\u0660\u0662\u0666-12-01",
    "2026-12-01T10:00:00+05:30\n",
]
# Offsets of a day and more, long fractions, `Z` after blanks, a final line break, impossible days.
TIMESTAMPS: list[Case] = (
    [(f"{text!r}", text) for text in _TIMESTAMPS]
    + [(f"in flow {text!r}", f"[{text}]") for text in _TIMESTAMPS[:11]]
    + [
        (f"tagged {text!r}", "!!timestamp " + json.dumps(text, ensure_ascii=False))
        for text in _TAGGED_TIMESTAMPS
    ]
    + [
        ("keys at one instant", "{2026-12-01T10:00:00+05:45: a, 2026-12-01T04:15:00Z: b}"),
        (
            "keys at one instant in year 1",
            "{0001-01-01T00:00:00+01:00: a, 0001-01-01T01:00:00+02:00: b}",
        ),
    ]
)

# Merges, `=` keys, sets, `!!omap`/`!!pairs` and aliases of collections being built, as keys.
MERGES: list[Case] = [
    ("merge source holding a merge", "a: &a {x: 1, <<: {y: 2}}\nb: {<<: [*a, {z: 3}]}"),
    ("merge alias of a list holding a scalar", "l: &l [&m {x: 1}, 1]\nd: {<<: *l}"),
    ("merge alias of a scalar", "s: &s 5\nd: {<<: *s}"),
    ("merge alias of a list of strings", "s: &s [a]\nd: {<<: *s}"),
    ("merge of value keys", "d: {<<: [{=: x}], =: y}"),
    ("merge of a list into a set", "!!set {<<: [{a: 1}, {b: 2}], c}"),
    ("value key and merge", "{=: x, <<: {=: y}}"),
    ("value key alias read as str", "[{&k =: x}, !!str {*k : y}]"),
    ("value key alias read after the merge", "[{&k =: x}, [!!str {*k : y}]]"),
    ("value key alias read before the merge", "[[{&k =: x}], !!str {*k : y}]"),
    ("omap scalar item after a pair", "!!omap [{a: 1}, b]"),
    ("pairs list item", "!!pairs [[a]]"),
    ("pairs on an empty mapping", "!!pairs {}"),
    ("omap first error", "!!omap [{a: 1, b: 2}, c]"),
    ("set on a scalar", "!!set a"),
    ("recursive key in a nested dict", "&a {k: {*a : 1}}"),
    ("recursive key in a key's dict", "&a [{? {x: *a} : 1}]"),
    ("recursive omap key", "&a !!omap [{*a : 1}]"),
    ("set as a key", "{? !!set {x} : 1}"),
    ("mutual merge", "&a {b: &b {<<: *a}, <<: *b}"),
    ("merge one alias twice", "- &a {x: 1}\n- {<<: [*a, *a]}"),
    (
        "chain of 100 merges",
        "- - &k1 {x: 1}\n"
        + "".join(f"  - &k{i} {{<<: *k{i - 1}}}\n" for i in range(2, 101))
        + "- {<<: *k100}\n",
    ),
    (
        "chain of 10 value keys",
        "- &v1 {=: x}\n"
        + "".join(f"- &v{i} {{=: *v{i - 1}}}\n" for i in range(2, 11))
        + "- !!str {=: *v10}\n",
    ),
    ("bool lowered with a final sigma", "!!bool \u03a3\u0391\u03a3"),
    ("bool lowered dotted capital i", "!!bool \u0130"),
    ("bool lowered titlecase", "!!bool \u01c5"),
    ("one nan aliased as two keys", "- &n !!float nan\n- {*n : 1, *n : 2}"),
]

# CPython formats `int()`'s message with `%.200R`: the literal's repr, cut to 200 characters.
# `float()`'s is not cut.
LONG_LITERALS: list[Case] = [
    ("int literal of 300 characters", "!!int " + "1" * 300 + "x"),
    ("int literal past the digit limit", "!!int " + "1" * 4301 + "x"),
    ("hex literal of 300 characters", "!!int 0x" + "g" * 300),
    ("octal literal of 300 characters", "!!int 0" + "8" * 300),
    ("binary literal of 300 characters", "!!int 0b" + "2" * 300),
    ("base 60 part of 300 characters", "!!int 1:" + "x" * 300),
    ("int literal of 300 non-ascii characters", "!!int " + "\u00e9" * 300),
    ("int literal with quotes", '!!int "' + "it's " * 60 + '"'),
    ("float literal of 300 characters", "!!float " + "x" * 300),
]

# Floats whose shortest repr is halfway between two candidates: Python's repr takes the even one.
FLOAT_TIES: list[Case] = [
    (
        "floats halfway between two shortest reprs",
        "[!!float -2909496874949.28125, !!float 24799108814695.0625, !!float 275208990648205.125,"
        " !!float -2210465037843301.25, !!float 805138848010533.25, !!float 805138848010533.75]",
    ),
]


class _Fuzz:
    """Random flow documents: scalars of every kind, collections of every tag, anchors, aliases
    (some of collections still being built), `<<` keys and keys that cannot be hashed."""

    SCALARS = (
        "1",
        "1.0",
        "true",
        "no",
        "~",
        "''",
        '""',
        "0x1F",
        "0755",
        "1:30",
        "1.5e+3",
        ".nan",
        ".inf",
        "-.inf",
        "2026-12-01",
        "2026-12-01T10:00:00Z",
        "2026-12-01T07:00:00-03:00",
        "2026-12-01 10:00:00",
        "a",
        "b",
        "'a'",
        '"b"',
        "'1'",
        "x y",
        "<<",
        "=",
        "'<<'",
        "-0.0",
        "0",
        "false",
        "9007199254740993",
        "9007199254740992.0",
        "\u00e9",
        '"\\u00e9"',
        "'it''s'",
        '"\\x00"',
        "1_000",
        "0b11",
        "+1",
        "-1",
        "18:30",
    )
    TAGS = (
        "!!str",
        "!!int",
        "!!float",
        "!!bool",
        "!!null",
        "!!timestamp",
        "!!binary",
        "!foo",
        "!",
        "!!merge",
        "!!value",
    )

    def __init__(self, seed: int) -> None:
        self.rng = random.Random(seed)  # noqa: S311 (a fixed corpus, not a secret)
        self.anchors: list[str] = []

    def _anchor(self) -> str:
        if self.rng.random() < 0.2:
            name = f"a{len(self.anchors) + 1}"
            self.anchors.append(name)
            return f"&{name} "
        return ""

    def node(self, depth: int = 0) -> str:
        roll = self.rng.random()
        if self.anchors and roll < 0.12:
            return "*" + self.rng.choice(self.anchors) + " "
        prefix = self._anchor()
        if depth >= 4 or roll < 0.55:
            if self.rng.random() < 0.15:
                prefix += self.rng.choice(self.TAGS) + " "
            return prefix + self.rng.choice(self.SCALARS)
        count = self.rng.randint(0, 4)
        if self.rng.random() < 0.4:
            tag = self.rng.choice(["", "", "", "!!omap ", "!!pairs ", "!!seq ", "!!set "])
            return prefix + tag + "[" + ", ".join(self.node(depth + 1) for _ in range(count)) + "]"
        tag = self.rng.choice(["", "", "", "!!set ", "!!map ", "!!omap ", "!!str "])
        pairs = []
        for _ in range(count):
            key = "<<" if self.rng.random() < 0.15 else self.node(depth + 1)
            pairs.append(f"{key.rstrip()} : {self.node(depth + 1)}")
        return prefix + tag + "{" + ", ".join(pairs) + "}"


FUZZ: list[Case] = [(f"seed {seed}", _Fuzz(seed).node()) for seed in range(300)]

_RESOLVE_FUZZ = random.Random(99)  # noqa: S311 (a fixed corpus, not a secret)
RESOLVE_FUZZ: list[str] = [
    "".join(
        _RESOLVE_FUZZ.choice("0123456789._:-+eExXbBoO~nNyYtTfFlLuUaAsS<=\n \t\u0663Z")
        for _ in range(_RESOLVE_FUZZ.randint(0, 9))
    )
    for _ in range(120)
]

# ---------------------------------------------------------------- loading


class _Observed(yaml.CSafeLoader):
    """`CSafeLoader`, watching which lists `!!omap` and `!!pairs` built, and which node's
    construction raised an exception that is not a `YAMLError`."""

    def __init__(self, stream: str) -> None:
        super().__init__(stream)
        self.pairs: set[int] = set()
        self.failed: Node | None = None

    def construct_object(self, node: Node, deep: bool = False) -> Any:
        try:
            data = super().construct_object(node, deep)
        except Exception as error:
            if not isinstance(error, yaml.YAMLError) and self.failed is None:
                self.failed = node
            raise
        if node.tag in ("tag:yaml.org,2002:omap", "tag:yaml.org,2002:pairs"):
            self.pairs.add(id(data))
        return data


@contextlib.contextmanager
def _any_int_size() -> Iterator[None]:
    """Python's `str()` of an int stops at 4300 digits; the tags hold every digit."""
    limit = sys.get_int_max_str_digits()
    sys.set_int_max_str_digits(0)
    try:
        yield
    finally:
        sys.set_int_max_str_digits(limit)


class _Tagger:
    """Tags a loaded value depth first, as the Rust constructor builds it."""

    def __init__(self, pairs: set[int]) -> None:
        self.pairs = pairs
        self.walking: set[int] = set()
        self.walked: dict[int, object] = {}
        self.recursive = False
        self.wide_set = False

    def tag(self, value: object) -> object:
        if value is None:
            return {"null": None}
        if isinstance(value, bool):
            return {"bool": value}
        if isinstance(value, int):
            with _any_int_size():
                return {"int": str(value)}
        if isinstance(value, float):
            return {"float": repr(value)}
        if isinstance(value, str):
            return {"str": _without_surrogates(value)}
        if isinstance(value, bytes):
            return {"binary": value.hex()}
        if isinstance(value, datetime.datetime):
            offset = value.utcoffset()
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
                    "iso": value.isoformat(),
                    "str": str(value),
                }
            }
        if isinstance(value, datetime.date):
            return {"date": [value.year, value.month, value.day]}
        if isinstance(value, list | dict | set):
            key = id(value)
            if key in self.walking:
                self.recursive = True
                return {"recursive": None}
            if key in self.walked:
                return self.walked[key]
            self.walking.add(key)
            tagged = self._collection(value)
            self.walking.discard(key)
            self.walked[key] = tagged
            return tagged
        msg = f"a value SafeConstructor does not build: {value!r}"
        raise TypeError(msg)

    def _collection(self, value: list[object] | dict[object, object] | set[object]) -> object:
        if isinstance(value, dict):
            return {"map": [[self.tag(key), self.tag(inner)] for key, inner in value.items()]}
        if isinstance(value, set):
            if len(value) > 1:
                self.wide_set = True
            items = [self.tag(item) for item in value]
            return {"set": sorted(items, key=lambda item: json.dumps(item, sort_keys=True))}
        # Only `!!omap` and `!!pairs` build tuples; an empty one is known by `pairs` alone.
        if id(value) in self.pairs or any(isinstance(item, tuple) for item in value):
            pairs: list[object] = []
            for pair in value:
                assert isinstance(pair, tuple)
                key, inner = pair
                pairs.append([self.tag(key), self.tag(inner)])
            return {"pairs": pairs}
        return {"seq": [self.tag(item) for item in value]}


def _mark(error: BaseException, name: str) -> list[int] | None:
    mark = getattr(error, name, None)
    if mark is None:
        return None
    return [mark.index, mark.line, mark.column]


def _pure_composer(text: str, error: yaml.YAMLError) -> dict[str, object]:
    """The pure composer's messages for the error the Cython one raised, at the same marks."""
    try:
        yaml.compose(text, Loader=yaml.SafeLoader)
    except yaml.composer.ComposerError as pure:
        for name in ("problem_mark", "context_mark"):
            ours, theirs = _mark(error, name), _mark(pure, name)
            assert (ours is None) == (theirs is None), (text, name)
            if ours is not None and theirs is not None:
                assert ours[1:] == theirs[1:], (text, name, ours, theirs)
        return {"problem": pure.problem, "context": pure.context}
    msg = f"the pure composer did not refuse {text!r}"
    raise AssertionError(msg)


def _error(text: str, error: BaseException, failed: Node | None) -> dict[str, object]:
    recorded: dict[str, object] = {
        "class": type(error).__name__,
        "yaml_error": isinstance(error, yaml.YAMLError),
        "str": str(error),
        "problem": getattr(error, "problem", None),
        "problem_mark": _mark(error, "problem_mark"),
        "context": getattr(error, "context", None),
        "context_mark": _mark(error, "context_mark"),
        "pure": None,
        "node_line": None,
    }
    if isinstance(error, yaml.composer.ComposerError):
        recorded["pure"] = _pure_composer(text, error)
    if not isinstance(error, yaml.YAMLError):
        assert failed is not None, text
        recorded["node_line"] = failed.start_mark.line
    return recorded


def _load(text: str, loader: type[yaml.CSafeLoader]) -> tuple[object, BaseException | None]:
    try:
        return yaml.load(text, Loader=loader), None  # noqa: S506 (safe loaders only)
    except Exception as error:
        return None, error


def record_load(name: str, text: str, *, shown_too: bool = True) -> dict[str, object]:
    case: dict[str, object] = {"name": name, "text": text}
    plain, plain_error = _load(text, yaml.CSafeLoader)
    loader = _Observed(text)
    try:
        value: object = loader.get_single_data()
        error: BaseException | None = None
    except Exception as raised:
        value, error = None, raised
    finally:
        loader.dispose()
    if error is not None or plain_error is not None:
        assert error is not None, (name, plain_error)
        assert plain_error is not None, (name, error)
        assert type(error) is type(plain_error), name
        assert str(error) == str(plain_error), name
        case["error"] = _error(text, error, loader.failed)
        return case
    tagger = _Tagger(loader.pairs)
    case["value"] = tagger.tag(value)
    assert _Tagger(set()).tag(plain) == _Tagger(set()).tag(value), name
    shown: tuple[str, str] | None = None
    if shown_too and not tagger.recursive and not tagger.wide_set:
        with contextlib.suppress(ValueError):  # an int past 4300 digits
            shown = str(value), repr(value)
    case["str"], case["repr"] = shown if shown is not None else (None, None)
    return case


# ---------------------------------------------------------------- the other sections


def record_resolve() -> list[dict[str, object]]:
    resolver = yaml.resolver.Resolver()
    values = [
        value
        for value in dict.fromkeys(IMPLICIT + RESOLVE_EXTRAS + RESOLVE_FUZZ)
        if len(value) <= 100
    ]
    return [
        {
            "value": value,
            "implicit": list(implicit),
            "tag": resolver.resolve(yaml.ScalarNode, value, implicit),  # type: ignore[no-untyped-call]
        }
        for value in values
        for implicit in RESOLVE_IMPLICIT
    ]


def record_equality() -> list[dict[str, object]]:
    text = "".join(f"- {item}\n" for item in EQUALITY_ITEMS)
    loaded = yaml.load(text, Loader=yaml.CSafeLoader)
    assert isinstance(loaded, list)
    assert len(loaded) == len(EQUALITY_ITEMS)
    matrix = [[bool(left == right) for right in loaded] for left in loaded]
    return [{"text": text, "items": EQUALITY_ITEMS, "equal": matrix}]


def _event(event: yaml.Event) -> dict[str, object]:
    start, end = event.start_mark, event.end_mark
    assert start is not None
    assert end is not None
    recorded: dict[str, object] = {
        "kind": type(event).__name__.removesuffix("Event"),
        "start": [start.index, start.line, start.column],
        "end": [end.index, end.line, end.column],
    }
    if isinstance(event, yaml.DocumentStartEvent):
        recorded["explicit"] = event.explicit
        recorded["version"] = list(event.version) if event.version is not None else None
    if isinstance(event, yaml.AliasEvent | yaml.ScalarEvent | yaml.CollectionStartEvent):
        recorded["anchor"] = event.anchor
    if isinstance(event, yaml.ScalarEvent | yaml.CollectionStartEvent):
        recorded["tag"] = event.tag
        recorded["implicit"] = (
            list(event.implicit) if isinstance(event, yaml.ScalarEvent) else event.implicit
        )
    if isinstance(event, yaml.ScalarEvent):
        recorded["value"] = event.value
    if isinstance(event, yaml.CollectionStartEvent):
        recorded["flow"] = event.flow_style
    return recorded


def record_events() -> list[dict[str, object]]:
    return [
        {"text": text, "events": [_event(event) for event in yaml.parse(text, yaml.CSafeLoader)]}
        for text in EVENT_TEXTS
    ]


# ---------------------------------------------------------------- `_safe_load` (M3, Task 4)

# `pyyaml_load.json`: what the api's `frontmatter._safe_load` answers, for
# `services/api/tests/pyyaml_load.rs`. Its own corpus is in private lists, which
# `record_pyyaml_scanner.py` (reading this file's public upper-case lists) leaves out.
LOAD_OUTPUT = Path(__file__).with_name("pyyaml_load.json")
SCANNER_RECORDER = Path(__file__).with_name("record_pyyaml_scanner.py")

# The scanner's texts longer than this are left out, to stay under the hook: its keys of 1024
# characters and more (`pyyaml_libyaml.json`'s `simple_keys` have them).
_LONGEST = 600

# A BOM: skipped by libyaml at the start of any line, by PyYAML at index 0 only.
_LOAD_BOM: list[Case] = [
    ("at a line start", "a: 1\n\ufeffb: 2"),
    ("two at the start", "\ufeff\ufeffa: 1"),
    ("after the document start", "---\n\ufeffa: 1"),
    ("after indentation", "a:\n  \ufeffb: 2"),
    ("inside a plain value", "a: x\ufeffy"),
    ("starting a plain value", "a: \ufeffb"),
    ("inside quotes", "a: '\ufeff' \nb: \"x\ufeff\""),
    ("inside a key", "a\ufeffb: 1"),
    ("alone in a sequence item", "- \ufeff\n- x"),
    ("in a literal", "a: |\n  x\ufeff\n  \ufeffy\n"),
    ("in a flow sequence", "[\ufeff, a\ufeff, \ufeffb]"),
    ("before a directive", "\ufeff%YAML 1.1\n--- x"),
    ("before a comment then on the next line", "\ufeff# c\n\ufeffa: 1"),
    ("at a line start then an error", "a: 1\n\ufeffb: ["),
    ("at a line start in a block sequence", "- a\n\ufeff- b"),
]

# `%YAML` and `%TAG`: libyaml reads 1.1 and 1.2 only, PyYAML any 1.x.
_LOAD_DIRECTIVES: list[Case] = [
    ("yaml 1.1", "%YAML 1.1\n--- x"),
    ("yaml 1.2", "%YAML 1.2\n--- x"),
    ("yaml 1.3", "%YAML 1.3\n--- x"),
    ("yaml 1.0", "%YAML 1.0\n--- x"),
    ("yaml 1.99", "%YAML 1.99\n--- {a: 1}"),
    ("yaml 2.0", "%YAML 2.0\n--- x"),
    ("yaml 0.9", "%YAML 0.9\n--- x"),
    ("yaml 1.3 with a comment", "%YAML 1.3 # c\n--- x"),
    ("yaml 1.3 twice", "%YAML 1.3\n%YAML 1.3\n--- x"),
    ("yaml 1.3 then a body", "%YAML 1.3\n---\na: [1, 2]\nb: !!str 3"),
    ("yaml 1.3 and a bom at a line start", "%YAML 1.3\n---\na: 1\n\ufeffb: 2"),
    ("yaml without a document start", "%YAML 1.1\nx"),
    ("yaml after a document", "a\n%YAML 1.1\n---\nb"),
    ("tag !", "%TAG ! tag:yaml.org,2002:\n--- !int 5"),
    ("tag !! redefined", "%TAG !! tag:example.com:\n--- !!int 5"),
    ("tag named", "%TAG !e! tag:example.com,2000:\n--- !e!foo x"),
    ("tag named for str", "%TAG !e! tag:yaml.org,2002:\n--- !e!str 12"),
    ("tag twice", "%TAG !e! a:\n%TAG !e! b:\n--- x"),
    ("tag undefined handle", "!e!foo x"),
    (
        "tag of the first document only",
        "%TAG !e! tag:yaml.org,2002:\n--- !e!str 1\n...\n--- !e!str 2",
    ),
    ("tag prefix with escapes", "%TAG !e! tag:%C3%A9:\n--- !e!x y"),
    ("tag prefix of bad utf-8", "%TAG !e! tag:%C0%80\n---\n!e!x y"),
    ("tag prefix local", "%TAG !e! !local-\n--- !e!x y"),
    ("tag and yaml", "%YAML 1.1\n%TAG !e! tag:yaml.org,2002:\n--- !e!int '7'"),
    ("unknown directive", "%FOO bar\n--- x"),
    ("unknown directive with no value", "%FOO\n--- x"),
    ("unknown directive then yaml 2.0", "%FOO bar\n%YAML 2.0\n--- x"),
    ("tag with a nul", "!%00 x"),
    ("tag with a nul inside", "!a%00b x"),
    ("tag with a nul in flow", "[!%00 x, !%00 [y]]"),
    ("tag of bad utf-8", "!%C0%80 x"),
    ("tag of bad utf-8 on a sequence", "!%C0%80 [a]"),
    ("tag of a cut utf-8 sequence", "!%F0%9F%98 x"),
    ("tag of an encoded surrogate", "!%ED%A0%80 x"),
]

# One text for each `ParserError` PyYAML 6.0.3 raises (its problem and context), the shortest a
# search over short texts found, and a few more.
_LOAD_PARSER_ERRORS: list[Case] = [
    (f"{index} {text!r}", text)
    for index, text in enumerate(
        [
            "%TAG !e! x\n%TAG !e! x\n",
            "*x, ",
            "[]*x",
            "[]&x ",
            "a\n: ",
            "*x\n- ",
            "%YAML 1.1\n...",
            "[]a",
            "%YAML 1.1\n",
            "[]!t ",
            "[][",
            "*x]",
            "[]{",
            "*x}",
            "%YAML 1.1\n%YAML 1.1\n",
            "- *x, ",
            "- a\n: ",
            "- !t *x",
            "- &x &x ",
            "- 'q'a",
            "- !t !t ",
            "- a\n? ",
            "- 'q'[",
            "- *x]",
            "- 'q'{",
            "- *x}",
            "? *x, ",
            "? a\n- ",
            ": ",
            "!t *x: ",
            "&x &x : ",
            "[]b: ",
            "!t !t : ",
            "? 'q'[",
            "? *x]",
            "? 'q'{",
            "? *x}",
            ", ",
            "- \n: ",
            "...",
            "- \n? ",
            "]",
            "}",
            "{!t - ",
            "{a\n: ",
            "{!t *x",
            "{&x &x ",
            "{'q'a",
            "{a",
            "{!t !t ",
            "{a? ",
            "{a[",
            "{a]",
            "{a{",
            "[, ",
            "[- ",
            "[: ",
            "[\n%YAML 1.1\n",
            "[\n...",
            "[\n---",
            "[",
            "[? ? ",
            "{]",
            "[}",
            "[!t - ",
            "[a\n: ",
            "[!t *x",
            "[&x &x ",
            "['q'a",
            "[a",
            "[!t !t ",
            "[a? ",
            "[a[",
            "[a{",
            "[a}",
            "!e!t x",
            "- *x\n  ? ",
            "- *x\n  - ",
            "? *x\n  ? ",
            "? *x\n  - ",
            "{a\n---\n",
            "[a\n---\n",
            "%YAML 2.0\n",
            "{a\n...",
            "[a\n...",
            "{a\n%YAML 1.1\n",
            "- a\n---\n- b",
            "a: [1, 2}",
            "a: {b: 1]",
            "[a, b}",
            "{a: b, c]",
            "- [a\n- b",
        ]
    )
]

# Texts the two readers part on: libyaml refuses and PyYAML reads, and the other way round.
_LOAD_BOTH_WAYS: list[Case] = [
    ("explicit key alone in flow", "[? ]"),
    ("explicit key alone in a flow line", "[\n? ]"),
    ("explicit key then a value in flow", "[? a : b, ? c]"),
    ("question mark inside a flow plain", "[a?b]"),
    ("surrogate escape", '"\\ud800"'),
    ("surrogate escape in a list", '[a, "\\udc00"]'),
    ("escape past unicode", '"\\U00110000"'),
    ("tab after a literal's indentation", "a: |\n  \tx\n  y"),
    ("tab after colon", "a:\tb"),
    ("tab inside a plain", "a: b\tc"),
    ("tab after an alias", "*a\t"),
    ("flow empty key", "{: x}"),
    ("tab before a flow value", "{a:\t1}"),
    ("tab in a flow sequence", "[a,\tb]"),
    ("colon in a flow plain", "[a:1]"),
    ("long key of 1024 characters", "k" * 1024 + ": v"),
    ("long key of 1025 characters", "k" * 1025 + ": v"),
    ("document marker inside quotes", '"a\n---\nb"'),
    ("tab in indentation", "\ta: 1"),
    ("comment after a tag", "!!str #c\nx"),
]


# The audit's edges of the pure parser: a parser error next to a scanner error (which the
# parser's look-ahead meets first), indentless sequences under `? ` keys and in values, empty
# values everywhere, `!` alone against `!!` and `!<!>`, anchors on empty nodes, `%TAG` handles
# across the documents of a stream, tags that are not UTF-8 or hold a NUL on libyaml's path, and
# directives between documents.
_LOAD_PARSER_EDGES: list[Case] = [
    (f"{index} {text!r}", text)
    for index, text in enumerate(
        [
            # look-ahead
            "[a, b c: d",
            "{a: b c: d}",
            "- a\n b: c\n- d",
            "[a]\n]",
            "[a] ]",
            "{a: 1} }",
            "- a\n- b\n  - c\n: d",
            "a: b\n  c: d\n'e",
            "[a, ?b]",
            "[a\n- b]",
            "a: [b, c]: d",
            "a: {b: c}: d",
            "- - a\n- b: c\n  d",
            "? a\n? b\n: c\n: d",
            "a:\n- b\n- c\nd",
            "a:\n  - b\n - c",
            "[,",
            "[a,,",
            "{a:,",
            "{,}",
            "[-]",
            "[- a]",
            "a: 'b\n'c",
            "- 'x'y",
            'a: "b" c',
            "a: |\n x\n y\n z: w",
            "a: >\n x\n- y",
            "%YAML 1.1\n%FOO\n--- [",
            "--- a\n--- [\n",
            "a\n---\n]",
            "!t\n- a",
            "&x\n- a",
            "[a]: b",
            "- [a]: b",
            "? [a]\n: b: c",
            "{? a: b}",
            "{? : }",
            "[? a: b, c]",
            "[a: b: c]",
            "{a: b: c}",
            # indentless sequences
            "? - a\n  - b\n: - c\n  - d",
            "?\n- a\n- b\n: c",
            "a:\n- b\n-\n- c",
            "? a\n:\n- b\n- c",
            "a:\n- b\nc:\n- d\n-",
            "a:\n-\nb: 1",
            "- a:\n  - b\n  c: d",
            "a: &x\n- b",
            "a: !!seq\n- b",
            "a: !!str\n- b",
            "? &k\n- a\n: v",
            "a:\n- - b\n  - c\n- d",
            "a:\n  - b\n-c",
            "a:\n- b\n  c: d",
            "a:\n- b\n c",
            # empty values
            "? ",
            ":",
            ": a",
            "- ",
            "-",
            "-\n-",
            "- \n- a\n- ",
            "[a, , b]",
            "[, a]",
            "[a, ]",
            "{a, , b}",
            "{a: , b: }",
            "{: }",
            "{:}",
            "[:]",
            "[: a]",
            "[a: ]",
            "? \n: \n? \n:",
            "a:\nb:\n",
            "? a\n?",
            "!!null",
            "!!str",
            "!!map",
            "!!seq",
            "&a",
            "&a !!str",
            "!!str &a",
            "- &a\n- *a",
            "{&a : b, c: *a}",
            "[&a , *a]",
            "? &a\n: *a",
            "&a [*a, &b , *b]",
            "- !!str\n- !\n- !!int",
            "[!!str , ! ]",
            "{!!str : !!int }",
            "--- &a\n...",
            "--- !!str\n",
            "---\n...",
            "--- \n--- ",
            # tags
            "! a",
            "!! a",
            "!<!> a",
            "!<!!> a",
            "!<tag:yaml.org,2002:str> 1",
            "!<!> 12",
            "! 12",
            "!!  a",
            "!<> a",
            "!a!b c",
            "!e! x",
            "%TAG !e! !\n--- !e! x",
            "%TAG !e! tag:yaml.org,2002:\n--- !e!str 1\n--- !e!str 2",
            "%TAG !e! tag:yaml.org,2002:\n--- !e!str 1\n...\n%TAG !e! tag:x:\n--- !e!str 2",
            "%TAG !! tag:x:\n--- !!str 1\n--- !!str 2",
            "%TAG ! tag:yaml.org,2002:\n--- !str 1\n--- !str 2",
            "%TAG !e! a\n%TAG !f! b\n--- [!e!x 1, !f!y 2]",
            "%YAML 1.1\n--- a\n...\n%YAML 1.1\n--- b",
            "%YAML 1.1\n--- a\n%YAML 1.1\n--- b",
            "--- a\n...\n%TAG !e! x\n--- b",
            "a\n...\n%FOO\n--- b",
            "%YAML 01.1\n--- x",
            "%YAML 1.01\n--- x",
            "%YAML 1.1\n--- !!str\n...\n--- !e!x\n",
            # tags that are not UTF-8, or hold a NUL, on libyaml's path
            "!%E0%80%80 x",
            "!%E2%82 x",
            "!%E2%82%41 x",
            "!%FF x",
            "!%80 x",
            "!%C2 x",
            "!%F5%80%80%80 x",
            "!\u00e9%C0%80 x",
            "!a%C0%80b%C0 x",
            "!%F0%9F%98%80%C0%80 x",
            "%TAG !e! a%00b\n--- !e!x y",
            "%TAG !e! a\n--- !e!%00 y",
            "!e%00!x y",
            "!!%00 y",
            "!<a%00b> y",
            "!<%C0%80> y",
            "[*x, !%C0%80 y]",
            "&a 1\n--- !%C0%80 y",
            "a: !%C0%80 x\nb: [",
            "!%C0%80 &a x",
            "{!%C0%80 a: b}",
            "- !%C0%80\n- x",
            "!%C3%A9 x",
            "!%C0%80 x\n...\n--- y",
            # directives between documents
            "%YAML 1.1\n---\na\n%YAML 1.1\n---\nb",
            "a\n%TAG !e! x\n---\nb",
            "--- a\n%YAML 1.1",
            "--- a\n...\n%YAML 1.1",
            "--- a\n...\n%YAML 1.1\n",
            "a\n...\n...",
            "--- a\n...\n...\n",
            "%YAML 1.3\n--- a\n...\n--- b",
            "%YAML 1.3\n--- a\n%YAML 1.1\n--- b",
        ]
    )
]

# A node with an anchor already defined and a tag that is not UTF-8: CParser checks the anchor
# before it decodes the tag, so the `ComposerError` sends `_safe_load` to pure PyYAML, whose
# scanner refuses the tag (a `YAMLError`, which `_load` reports at its line).
_LOAD_ANCHOR_BEFORE_BAD_TAG: list[Case] = [
    ("in a flow sequence", "[&a 1, &a !%C0%80 x]"),
    ("in a block sequence", "- &a 1\n- &a !%C0%80 x"),
    ("tag before the anchor", "- &a 1\n- !%C0%80 &a x"),
    ("on a collection", "- &a 1\n- &a !%C0%80 [b]"),
    ("inside the anchored node", "&a [&a !%C0%80 x]"),
]


def _without_surrogates(text: str) -> str:
    """The text, each lone surrogate as U+FFFD (ruling: a Rust `String` holds none)."""
    return "".join("\ufffd" if 0xD800 <= ord(char) <= 0xDFFF else char for char in text)


class _ObservedPure(yaml.SafeLoader):
    """`SafeLoader`, watching as `_Observed` does."""

    def __init__(self, stream: str) -> None:
        super().__init__(stream)
        self.pairs: set[int] = set()
        self.failed: Node | None = None

    def construct_object(self, node: Node, deep: bool = False) -> Any:
        try:
            data = super().construct_object(node, deep)
        except Exception as error:
            if not isinstance(error, yaml.YAMLError) and self.failed is None:
                self.failed = node
            raise
        if node.tag in ("tag:yaml.org,2002:omap", "tag:yaml.org,2002:pairs"):
            self.pairs.add(id(data))
        return data


def _watched(
    text: str, loader: type[_Observed] | type[_ObservedPure]
) -> tuple[dict[str, object], object]:
    """A load's outcome, the tagged `value` or the `error`, and the value itself."""
    try:
        # The pure reader refuses a character it cannot print as it is made.
        watching = loader(text)
    except yaml.YAMLError as error:
        return {"error": _load_error(error, None)}, None
    try:
        value: object = watching.get_single_data()
    except Exception as error:
        return {"error": _load_error(error, watching.failed)}, None
    finally:
        watching.dispose()
    return {"value": _Tagger(watching.pairs).tag(value)}, value


def _load_error(error: BaseException, failed: Node | None) -> dict[str, object]:
    yaml_error = isinstance(error, yaml.YAMLError)
    problem = getattr(error, "problem", None)
    return {
        "class": type(error).__name__,
        "yaml_error": yaml_error,
        "problem": problem if yaml_error else str(error),
        "problem_mark": _mark(error, "problem_mark"),
        "context": getattr(error, "context", None),
        "context_mark": _mark(error, "context_mark"),
        "node_line": None if failed is None or yaml_error else failed.start_mark.line,
    }


def record_safe_load(name: str, text: str, *, task2: bool = False) -> dict[str, object]:
    """`_safe_load(text)`, which path answered, and `yaml.load(text, Loader=SafeLoader)` (`pure`)
    when it answers otherwise. For a case of `pyyaml_libyaml.json` (`task2`), the text and a
    libyaml answer are that golden's, and left out."""
    from vt_api.domain.notebook.frontmatter import _safe_load

    try:
        answer: object = _safe_load(text)
        raised: BaseException | None = None
    except Exception as error:
        answer, raised = None, error
    libyaml, libyaml_value = _watched(text, _Observed)
    refused = libyaml.get("error")
    libyaml_refused = isinstance(refused, dict) and bool(refused["yaml_error"])
    pure, pure_value = _watched(text, _ObservedPure)
    outcome, value = (pure, pure_value) if libyaml_refused else (libyaml, libyaml_value)
    if raised is None:
        assert "value" in outcome, name
        assert _Tagger(set()).tag(answer) == _Tagger(set()).tag(value), name
    else:
        recorded = outcome.get("error")
        assert isinstance(recorded, dict), (name, raised)
        assert recorded["class"] == type(raised).__name__, (name, raised)
    case: dict[str, object] = {"name": name}
    if not task2:
        case["text"] = text
    case["path"] = "pure" if libyaml_refused else "libyaml"
    if libyaml_refused or not task2:
        case |= outcome
    case["pure"] = None if pure == outcome else pure
    return case


def _load_event(event: yaml.Event) -> dict[str, object]:
    recorded = _event(event)
    if isinstance(event, yaml.ScalarEvent):
        recorded["value"] = _without_surrogates(event.value)
        recorded["style"] = event.style
    return recorded


def record_parse(name: str, text: str) -> dict[str, object]:
    """`yaml.parse(text, Loader=yaml.SafeLoader)`: the events yielded, then the error if any."""
    events: list[dict[str, object]] = []
    error: dict[str, object] | None = None
    try:
        for event in yaml.parse(text, Loader=yaml.SafeLoader):
            events.append(_load_event(event))
    except Exception as raised:
        error = _load_error(raised, None)
    return {"name": name, "text": text, "events": events, "error": error}


def _scanner_corpus() -> dict[str, list[Case]]:
    """`record_pyyaml_scanner.py`'s own corpus (Task 3), read without writing its bytecode."""
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("record_pyyaml_scanner", SCANNER_RECORDER)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    corpus: dict[str, list[Case]] = module.scanner_corpus()
    for cases in corpus.values():
        for _, text in cases:
            assert not any(0xD800 <= ord(char) <= 0xDFFF for char in text)
    return corpus


def record_load_golden(task2: dict[str, list[Case]]) -> None:
    own = {
        "bom": _LOAD_BOM,
        "directives": _LOAD_DIRECTIVES,
        "parser_errors": _LOAD_PARSER_ERRORS,
        "both_ways": _LOAD_BOTH_WAYS,
        "parser_edges": _LOAD_PARSER_EDGES,
        "anchor_before_bad_tag": _LOAD_ANCHOR_BEFORE_BAD_TAG,
    }
    scanner = {
        f"scanner {name}": [(case, text) for case, text in cases if len(text) <= _LONGEST]
        for name, cases in _scanner_corpus().items()
    }
    parsed: list[Case] = [case for cases in own.values() for case in cases]
    parsed += [(f"documents {name}", text) for name, text in task2["documents"]]
    golden = {
        "versions": {
            "pyyaml": yaml.__version__,
            "libyaml": yaml._yaml.get_version_string(),
            "python": ".".join(str(part) for part in sys.version_info[:3]),
        },
        "safe_load": {
            **{
                f"libyaml {section}": [
                    record_safe_load(name, text, task2=True) for name, text in cases
                ]
                for section, cases in task2.items()
            },
            **{
                section: [record_safe_load(name, text) for name, text in cases]
                for section, cases in (scanner | own).items()
            },
        },
        "parse": [record_parse(name, text) for name, text in parsed],
    }
    dumped = _dump_load(golden)
    assert json.loads(dumped) == golden
    size = len(dumped.encode("utf-8"))
    assert size < 1000 * 1024, f"pyyaml_load.json would be {size} bytes"
    LOAD_OUTPUT.write_text(dumped, encoding="utf-8")


def _dump_load(golden: dict[str, Any]) -> str:
    """`pyyaml_load.json`, one case per line."""

    def block(items: list[Any]) -> str:
        return "[\n" + ",\n".join(json.dumps(item, separators=(",", ":")) for item in items) + "\n]"

    sections = ",\n".join(
        f"{json.dumps(name)}: {block(cases)}" for name, cases in golden["safe_load"].items()
    )
    parts = [
        f'"versions": {json.dumps(golden["versions"])}',
        f'"safe_load": {{\n{sections}\n}}',
        f'"parse": {block(golden["parse"])}',
    ]
    return "{\n" + ",\n".join(parts) + "\n}\n"


def main() -> None:
    assert yaml.__version__ == "6.0.3", yaml.__version__
    assert yaml.__with_libyaml__
    sections: dict[str, list[Case]] = {
        "implicit": [(form, form) for form in IMPLICIT],
        "styles": STYLES,
        "anchors": ANCHORS + MERGES,
        "keys": KEYS,
        "line_ends": LINE_ENDS,
        "tags": TAGS,
        "escapes": ESCAPES + LONG_LITERALS,
        "conversions": CONVERSIONS + NUMBERS,
        "control": CONTROL,
        "line_breaks": LINE_BREAKS,
        "documents": DOCUMENTS,
        "printed": PRINTED + FLOAT_TIES,
        "order": ORDER,
        "simple_keys": SIMPLE_KEYS,
        "marks": MARKS,
        "binary": BINARY,
        "timestamps": TIMESTAMPS,
        "fuzz": FUZZ,
    }
    for cases in sections.values():
        names = [name for name, _ in cases]
        assert len(names) == len(set(names)), [n for n in names if names.count(n) > 1]
    golden = {
        "versions": {"pyyaml": yaml.__version__, "libyaml": yaml._yaml.get_version_string()},
        "load": {
            section: [
                record_load(name, text, shown_too=section != "simple_keys") for name, text in cases
            ]
            for section, cases in sections.items()
        },
        "resolve": record_resolve(),
        "equality": record_equality(),
        "events": record_events(),
    }
    OUTPUT.write_text(_dump(golden), encoding="utf-8")
    record_load_golden(sections)


def _dump(golden: dict[str, Any]) -> str:
    """The golden as JSON, one case per line: small diffs, and well under the 1 MB hook."""

    def block(items: list[Any]) -> str:
        return "[\n" + ",\n".join(json.dumps(item, separators=(",", ":")) for item in items) + "\n]"

    load = ",\n".join(
        f"{json.dumps(name)}: {block(cases)}" for name, cases in golden["load"].items()
    )
    parts = [
        f'"versions": {json.dumps(golden["versions"])}',
        f'"load": {{\n{load}\n}}',
        *(
            f"{json.dumps(name)}: {block(golden[name])}"
            for name in ("resolve", "equality", "events")
        ),
    ]
    return "{\n" + ",\n".join(parts) + "\n}\n"


if __name__ == "__main__":
    main()
