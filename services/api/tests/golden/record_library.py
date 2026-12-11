"""Record `library.json`: the library's rules as the Python api has them
(`vt_api.domain.library.{paths,notes,search,dashboard}`), for
`services/api/tests/library_domain.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_library.py

The sections:
- `library_path`: hostile paths (control characters, backslashes, `..`, dots, blank parts, quotes,
  which make `repr` choose `"`, characters `repr` escapes, 1024 and 1025 characters), each read
  with `note=False` and `note=True`: `path`, `str()` of the result, or `error`, the
  `LibraryPathError`'s message.
- `note_name`: hostile names, and `name` or `error`.
- `protection`: paths and kinds, and the two reasons (`null` where allowed).
- `trash_target`: a path, a kind, the paths taken, and the target.
- `titles`: `note_kind` and `note_title` over paths, front matter (as YAML, read with
  `split_front_matter`; `null` for none) and bodies, every line break Python's `splitlines` knows
  among them.
- `fold`: texts and `fold` of each.
- `search`: notes (`[path, title, text]`) and queries: the hits, each `[path, title, name_match,
  snippets]`. The same search given every note's folded text gives the same hits (checked here).
- `days`: session notes started near midnight in several offsets, read by `read_session_meta`
  with the local zone at UTC-3 (`TZ=ART3`): each note's `started` day, then `streak` over those
  days and `week_figures` on `today`.
- `when`: the library service's `_when` over modification times in nanoseconds (`ns`, as text):
  the UTC time `[year, month, day, hour, minute, second, microsecond]` it gives, or `null` where
  Python's `datetime.fromtimestamp` refuses (outside the years 1 to 9999, or past `time_t`).
- `json`: front matter (`yaml`, between the fences of a note) read by the library service's
  `_parse`, then each property through its `_json`, as `_view` shows it. An integer outside
  `[-2**63, 2**64)` is written `{"int": "<digits>"}` (Rust's rulings take it from there); sets
  hold one element at most, since Python's order is its hash order.
"""

import json
import os
import sys
import time
import unicodedata
from datetime import date
from pathlib import Path, PurePosixPath
from typing import Any, Literal

from vt_api.domain.library.dashboard import streak, week_figures
from vt_api.domain.library.notes import note_kind, note_title
from vt_api.domain.library.paths import (
    LibraryPathError,
    library_path,
    note_name,
    protection,
    trash_target,
)
from vt_api.domain.library.search import fold, search
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.session import SessionMeta, read_session_meta
from vt_api.ports.notebook import Stamp
from vt_api.services.library import _json, _parse, _when

OUTPUT = Path(__file__).with_name("library.json")


_ACUTE = "\N{COMBINING ACUTE ACCENT}"
_CIRCUMFLEX = "\N{COMBINING CIRCUMFLEX ACCENT}"


def _wide(text: str) -> str:
    """`text` in fullwidth letters."""
    return "".join(chr(ord(char) + 0xFEE0) for char in text)


Kind = Literal["file", "folder"]

# ---------------------------------------------------------------- paths

_LONGEST = ("a" * 99 + "/") * 10 + "b" * 21 + ".md"
_WIDE = ("é" * 99 + "/") * 10 + "é" * 21 + ".md"
_ASTRAL = ("\U0001f600" * 99 + "/") * 10 + "\U0001f600" * 21 + ".md"

PATHS: list[str] = [
    "",
    "notes/a.md",
    "notes/a b.md",
    "Guía #2 100%?.md",
    "sessions",
    _LONGEST,
    _LONGEST[:-3] + "x.md",
    _WIDE,
    _WIDE[:-3] + "x.md",
    _ASTRAL,
    _ASTRAL[:-3] + "x.md",
    "/a.md",
    "//a.md",
    "/",
    "a/../b.md",
    "..",
    "a/..",
    "../a.md",
    ".",
    "./a.md",
    "a/./b.md",
    "...",
    "a/...md",
    ".tutor/state.json",
    ".trash/a.md",
    "a/.hidden/b.md",
    "notes/.md",
    "a\\b.md",
    "a\\..\\b.md",
    "a//b.md",
    "a/",
    " ",
    "a/ /b.md",
    "notes/   ",
    "\N{IDEOGRAPHIC SPACE}/a.md",
    "a/\N{NO-BREAK SPACE}.md",
    "notes/a\x00b.md",
    "notes/a\x7fb.md",
    "\x01notes/a.md",
    "notes/a.md\x1f",
    "notes/a\x85b.md",
    "notes/a\N{LINE SEPARATOR}b.md",
    "notes/a\N{ZERO WIDTH SPACE}b.md",
    "notes/\N{ZERO WIDTH NO-BREAK SPACE}a.md",
    "notes/a'b.md",
    'notes/a"b.md',
    "notes/a'\"b.md",
    "notes/a'b/../c.md",
    'notes/a"b/../c.md',
    "notes/a'\"b/../c.md",
    "/notes/a'b.md",
    "notes/a'b\\c.md",
    "notes/é\N{COMBINING ACUTE ACCENT}\U0001f600/../x.md",
    "notes/a.MD",
    "notes/a.md.",
    "notes/a. md",
    "notes/a.md ",
    "notes/a.md.md",
    "notes/a..b.md",
    "notes/v1.2/a.b.md",
    "%2e%2e/a.md",
    "notes/~/$HOME.md",
    "a.md/b",
    "notes",
    "notes/a",
    "notes/a.txt",
    "a\\",
    "a/\\",
    "\\",
]

NAMES: list[str] = [
    " Plan ",
    "x.md",
    "Guía #2 100%?",
    "a" * 117,
    "a" * 117 + ".md",
    "a" * 118,
    "é" * 117,
    "\U0001f600" * 117,
    "\U0001f600" * 118,
    "",
    "   ",
    "   .md",
    ".x",
    "  .x",
    ".md",
    "..",
    ".",
    "a/b",
    "a\\b",
    "a\x00b",
    "Plan\x7fB",
    "\tPlan\n",
    "\r\nPlan\r\n",
    "\x1cPlan\x1f",
    "\x85x",
    "\N{IDEOGRAPHIC SPACE}x\N{IDEOGRAPHIC SPACE}",
    "\N{NO-BREAK SPACE}",
    "\N{ZERO WIDTH SPACE}x",
    "x.MD",
    "a.b",
    "a..b",
    "notes.md.md",
    "  mi  nota  ",
    "a'b",
    'a"b',
    "100%",
]

PROTECTION: list[tuple[str, Kind]] = [
    ("sessions", "folder"),
    ("exercises", "folder"),
    ("guides", "folder"),
    ("progress.md", "file"),
    ("exercises/past-simple.md", "file"),
    ("sessions/2026-12-02-1532.md", "file"),
    ("guides/x", "folder"),
    ("notes/a.md", "file"),
    ("sessions", "file"),
    ("progress.md", "folder"),
    ("exercises", "file"),
    ("exercises/sub", "folder"),
    ("exercises/sub/a.md", "file"),
    ("exercises/.md", "file"),
    ("notes/progress.md", "file"),
    ("guides/exercises", "folder"),
]

TRASH: list[tuple[str, Kind, list[str]]] = [
    ("a/b.md", "file", []),
    ("a/b.md", "file", [".trash/a/b.md"]),
    ("a/b.md", "file", [".trash/a/b.md", ".trash/a/b 2.md", ".trash/a/b 4.md"]),
    ("a/c", "folder", [".trash/a/c"]),
    ("a/v1.2", "folder", [".trash/a/v1.2"]),
    ("a/README", "file", [".trash/a/README"]),
    ("a/a.b.md", "file", [".trash/a/a.b.md"]),
    ("a/a.", "file", [".trash/a/a."]),
    ("a/a..md", "file", [".trash/a/a..md"]),
    ("a/x.tar.gz", "file", [".trash/a/x.tar.gz"]),
    ("a/Guía #2 100%?.md", "file", [".trash/a/Guía #2 100%?.md"]),
    ("a/b 2.md", "file", [".trash/a/b 2.md"]),
    ("b.md", "file", [".trash/b.md"]),
    ("a/notes.md", "folder", [".trash/a/notes.md"]),
    ("a/b.md", "file", [".trash/b.md", ".trash/c/b.md", ".trash/a/b.md/x"]),
    ("a/\U0001f600.md", "file", [".trash/a/\U0001f600.md"]),
    ("a/b.md", "file", [".trash/a/b.md", *(f".trash/a/b {n}.md" for n in range(2, 12))]),
]

# ---------------------------------------------------------------- notes

_BREAKS = [
    "\n",
    "\r\n",
    "\r",
    "\x0b",
    "\x0c",
    "\x1c",
    "\x1d",
    "\x1e",
    "\x85",
    "\N{LINE SEPARATOR}",
    "\N{PARAGRAPH SEPARATOR}",
]

TITLES: list[tuple[str, str | None, str]] = [
    ("notes/my plan.md", None, ""),
    ("notes/my plan.md", None, "# Past simple\n"),
    ("notes/my plan.md", "title: Practising\n", "# Past simple\n"),
    ("notes/my plan.md", "title: '  Two  spaces \t'\n", ""),
    ("notes/my plan.md", "title: '   '\n", "# Heading\n"),
    ("notes/my plan.md", "title: [a, b]\n", "# Heading\n"),
    ("notes/my plan.md", "title: 12\n", "# Heading\n"),
    ("notes/my plan.md", "title: 2026-12-01\n", ""),
    ("notes/my plan.md", "title: '\N{IDEOGRAPHIC SPACE}T\N{NO-BREAK SPACE}'\n", ""),
    ("notes/my plan.md", 'title: "\\x1cT\\x1f"\n', ""),
    ("notes/my plan.md", None, "#\n# Past simple\n"),
    ("notes/my plan.md", None, "#hashtag\n# \t \n## Level 2\n"),
    ("notes/my plan.md", None, "#  \N{IDEOGRAPHIC SPACE} Spaced \N{NO-BREAK SPACE}\n"),
    ("notes/my plan.md", None, " # Not first\n# First\n"),
    ("notes/my plan.md", None, "#\t Tab after the hash\n# Space\n"),
    ("notes/phrasal.verbs.get.md", None, ""),
    ("sessions/2026-12-02-1532.md", "type: session\n", ""),
    ("notes/a.", None, ""),
    ("notes/.md", None, ""),
    ("notes/x", None, ""),
    ("progress.md", "type: guide\n", ""),
    ("notes/a.md", "type: exercises\n", ""),
    ("notes/a.md", "type: [session]\n", ""),
    ("notes/a.md", "type: recipe\n", ""),
    ("exercises/a.md", "type: 5\n", ""),
    ("guides/x/y.md", None, ""),
    ("notes/progress.md", "type: progress\n", ""),
    *[
        (f"notes/b{index}.md", None, f"Intro{line_break}# Title {index}{line_break}more")
        for index, line_break in enumerate(_BREAKS)
    ],
    *[
        (f"notes/c{index}.md", None, f"# Title{line_break}rest of it")
        for index, line_break in enumerate(_BREAKS)
    ],
    *[
        (f"notes/d{index}.md", None, f"Intro # not{line_break}")
        for index, line_break in enumerate(_BREAKS)
    ],
]

# ---------------------------------------------------------------- search

FOLD: list[str] = [
    "",
    "Guía",
    unicodedata.normalize("NFD", "Guía"),
    "ÑANDÚ",
    "Straße",
    "STRASSE",
    "ẞ",
    "İstanbul",
    "ﬁn ﬀ ﬃ ﬄ",
    "ÅNGSTRÖM",
    "한국어",
    "ŉ",
    "Ⅻ ℃ ½ ²",
    _wide("Get"),
    "ΣΑΣ ς",
    "ᏸᏹ",
    "ǅ",
    "\U0001f44d\U0001f3fd \U0001f468\N{ZERO WIDTH JOINER}\U0001f469\N{ZERO WIDTH JOINER}\U0001f467",
    "a\N{COMBINING ACUTE ACCENT}\N{COMBINING CIRCUMFLEX ACCENT}\N{COMBINING TILDE}",
    "\N{COMBINING ACUTE ACCENT}",
    "e\N{COMBINING ACUTE ACCENT}e\N{COMBINING ACUTE ACCENT}",
    "¿Qué TAL?",
]

_FILLER = "and so on " * 15
_NFC = "café"
_NFD = unicodedata.normalize("NFD", "café")

SEARCH_NOTES: list[tuple[str, str, str]] = [
    ("notes/nfc.md", "Bar", f"Un {_NFC} solo. " + _FILLER + f"Otro {_NFD} doble."),
    ("notes/nfd.md", unicodedata.normalize("NFD", "Guía rápida"), f"{_NFD} {_NFD}"),
    ("notes/de.md", "Deutsch", "Die Straße und die STRASSE, und ẞ groß."),
    ("notes/lig.md", "Ligaturen", "Le ﬁn, l'oﬃce, ﬀ et ﬄ."),
    ("notes/emoji.md", "Emoji \U0001f600", "I \U0001f44d\U0001f3fd get it \U0001f600 get"),
    (
        "notes/marks.md",
        "Marks",
        f"a{_ACUTE}{_CIRCUMFLEX}b get{_ACUTE} x{_ACUTE}{_ACUTE}y",
    ),
    ("notes/edges.md", "Edges", "get at the start and at the end get"),
    ("notes/twice.md", "Twice", "get and get again, " + _FILLER + "get"),
    ("notes/korean.md", "한국어", "저는 한국어를 배워요. 한국"),
    ("notes/greek.md", "Ελληνικά", "ΣΑΣ λέξεις σας"),
    (
        "notes/wide.md",
        _wide("Wide"),
        _wide("Get") + " " + _wide("up") + " and get up",
    ),
    ("notes/long.md", "Long", "ß" * 80 + "get" + "é" * 80 + "get" + "\U0001f600" * 80),
    ("guides/get-up.md", "Phrasal", "Nothing to see."),
    ("notes/a.b.get.md", "Dotted", "No match here."),
    ("notes/.md", "Hidden name", "get"),
    ("notes/empty.md", "", ""),
    ("notes/turkish.md", "İstanbul", "Iİ\N{LATIN SMALL LETTER DOTLESS I}i istanbul İSTANBUL"),
    ("notes/cherokee.md", "Cherokee", "ᏸᏹ ᏰᏱ"),
    ("notes/roman.md", "Roman Ⅻ", "Chapter Ⅻ and chapter xii, ½ and 1\N{FRACTION SLASH}2"),
]

QUERIES: list[str] = [
    "get",
    "GET",
    "  get  ",
    "g",
    "",
    "ß",
    "ss",
    "strasse",
    "ẞ",
    "cafe",
    "café",
    _NFD,
    "CAFÉ",
    "guia",
    "fi",
    "ﬁ",
    "ffi",
    "\U0001f600",
    "\U0001f44d",
    "\U0001f44d\U0001f3fd",
    "a\N{COMBINING ACUTE ACCENT}",
    "ab",
    "한국",
    "ㅎ",
    "σας",
    "ΣΑΣ",
    "get\N{COMBINING ACUTE ACCENT}",
    "istanbul",
    "i\N{COMBINING DOT ABOVE}",
    "ᏸ",
    "Ᏸ",
    "xii",
    "Ⅻ",
    "1\N{FRACTION SLASH}2",
    "1/2",
    _wide("get"),
    "wide",
    "dotted",
    "md",
    ".md",
    "hidden",
    "an",
    "and",
    "é",
    "e\N{COMBINING ACUTE ACCENT}",
]

# ---------------------------------------------------------------- days

_NOTE = "---\ntype: session\nstarted: {started}\n{ended}notes: done\n---\n\n## Conversation\n"

# (started, ended) as written in the front matter.
DAYS: list[tuple[str, str | None]] = [
    ("'2026-12-02T23:30:00-03:00'", "'2026-12-03T00:10:00-03:00'"),  # Wednesday night in UTC-3
    ("'2026-12-03T00:30:00+01:00'", "'2026-12-03T00:50:00+01:00'"),  # Wednesday 23:30 in UTC
    ("'2026-12-01T23:59:59+14:00'", "'2026-12-02T00:20:00+14:00'"),
    ("'2026-11-30T00:00:00-12:00'", "'2026-11-30T00:45:00-12:00'"),  # Monday, far west
    ("'2026-11-29T23:59:00+00:00'", "'2026-11-30T00:30:00+00:00'"),  # Sunday: last week
    ("2026-12-01 22:00:00", "2026-12-01 22:30:00"),  # naive: UTC-3, the local zone
    ("'2026-12-04T01:00:00Z'", None),
    ("'2026-12-05T10:00:00+05:45'", "'2026-12-05T04:30:00Z'"),  # ends 15 min later
    ("'2026-12-06T23:00:00-03:00'", "'2026-12-07T02:00:00Z'"),  # Sunday: this week
]
_TODAYS = [date(2026, 12, 2), date(2026, 12, 3), date(2026, 12, 6), date(2026, 12, 7)]

# ---------------------------------------------------------------- recording


def record_path(raw: str, note: bool) -> dict[str, object]:
    case: dict[str, object] = {"raw": raw, "note": note}
    try:
        case["path"] = str(library_path(raw, note=note))
    except LibraryPathError as error:
        case["error"] = error.message
    return case


def record_name(name: str) -> dict[str, object]:
    case: dict[str, object] = {"name": name}
    try:
        case["result"] = note_name(name)
    except LibraryPathError as error:
        case["error"] = error.message
    return case


def record_title(path: str, front: str | None, body: str) -> dict[str, object]:
    properties = None if front is None else split_front_matter(f"---\n{front}---\n")[0]
    return {
        "path": path,
        "front": front,
        "body": body,
        "kind": note_kind(PurePosixPath(path), properties),
        "title": note_title(PurePosixPath(path), properties, body),
    }


def record_search(query: str) -> dict[str, object]:
    hits = search(query, SEARCH_NOTES)
    folded = {path: fold(text) for path, _, text in SEARCH_NOTES}
    assert search(query, SEARCH_NOTES, folded=folded) == hits, query
    return {
        "query": query,
        "hits": [
            [hit.path, hit.title, hit.name_match, [list(snippet) for snippet in hit.snippets]]
            for hit in hits
        ],
    }


def record_days() -> list[dict[str, object]]:
    os.environ["TZ"] = "ART3"
    time.tzset()
    metas: list[SessionMeta] = []
    for index, (started, ended) in enumerate(DAYS):
        text = _NOTE.format(started=started, ended="" if ended is None else f"ended: {ended}\n")
        meta = read_session_meta(PurePosixPath(f"sessions/n{index}.md"), text)
        assert meta is not None, started
        metas.append(meta)
    days = {meta.started.date() for meta in metas}
    return [
        {
            "notes": [
                _NOTE.format(started=started, ended="" if ended is None else f"ended: {ended}\n")
                for started, ended in DAYS
            ],
            "started_days": [meta.started.date().isoformat() for meta in metas],
            "today": today.isoformat(),
            "streak": list(streak(days, today)),
            "week": list(week_figures(metas, today)),
        }
        for today in _TODAYS
    ]


# ---------------------------------------------------------------- the library service's views

WHEN_NS = [
    0,
    1,
    -1,
    499,
    500,
    501,
    1_499,
    1_500,
    2_500,
    999_999_499,
    999_999_500,
    999_999_999,
    -999_999_999,
    1_764_680_400_000_000_000,
    1_764_680_400_123_456_789,
    1_764_680_400_000_000_500,
    1_764_680_400_999_999_999,
    1_796_083_200_000_001_500,
    1_796_083_200_000_002_500,
    -1_000_000_000,
    -86_400_000_000_123,
    -62_135_596_800_000_000_000,
    -62_135_596_799_999_999_999,
    -62_135_596_801_000_000_000,
    -62_135_596_800_000_001_000,
    253_402_300_799_000_000_000,
    253_402_300_799_999_999_000,
    253_402_300_799_999_999_999,
    253_402_300_800_000_000_000,
    253_402_300_900_000_000_000,
    2**63 - 1,
    -(2**63),
    10**30,
    -(10**30),
]


def record_when() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []
    for ns in WHEN_NS:
        at = _when(Stamp(mtime_ns=ns, size=0))
        utc = (
            None
            if at is None
            else [at.year, at.month, at.day, at.hour, at.minute, at.second, at.microsecond]
        )
        if at is not None:
            assert at.utcoffset() is not None
            assert not at.utcoffset()
        cases.append({"ns": str(ns), "utc": utc})
    return cases


_LONG = "1" * 400
_ONES = ", ".join(["1"] * 10_005)
_BOMB = (
    "a: &a [lol, lol, lol, lol, lol, lol, lol, lol, lol, lol]\n"
    "b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\n"
    "c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\n"
    "d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c, *c]\n"
    "e: [*d, *d]\n"
)

_PAIRS = ", ".join(f"{{k{number}: {number}}}" for number in range(3_336))
"""3,336 one-key mappings: an ordered map whose pairs (a tuple, a key and a value each) run out
of the budget in the middle of a pair."""

JSON_CASES: list[tuple[str, str]] = [
    (
        "scalars",
        "s: text\n"
        "u: Guía ✓\n"
        "quoted: '2026-12-01'\n"
        "t: true\n"
        "yes: yes\n"
        "f: false\n"
        "n: null\n"
        "tilde: ~\n"
        "e:\n"
        "zero: 0\n"
        "neg: -1\n"
        "plus: +7\n"
        "hex: 0x1F\n"
        "octal: 017\n"
        "o_octal: 0o17\n"
        "binary: 0b101\n"
        "under: 1_000\n"
        "sexagesimal: 1:30\n"
        "max_i64: 9223372036854775807\n"
        "min_i64: -9223372036854775808\n"
        "past_i64: 9223372036854775808\n"
        "max_u64: 18446744073709551615\n"
        "past_u64: 18446744073709551616\n"
        "below_i64: -9223372036854775809\n"
        "big: 123456789012345678901234567890\n"
        f"huge: {_LONG}\n"
        f"negative_huge: -{_LONG}\n"
        "half: 0.5\n"
        "one: 1.0\n"
        "minus_zero: -0.0\n"
        "tiny: 1.0e-300\n"
        "large: 1.0e+300\n"
        "dot: .5\n"
        "inf: .inf\n"
        "ninf: -.inf\n"
        "nan: .nan\n",
    ),
    (
        "dates",
        "day: 2026-12-01\n"
        "naive: 2026-11-29 10:00:00\n"
        "t_naive: 2026-11-29T10:00:00\n"
        "fraction: 2026-11-29 10:00:00.123\n"
        "micro: 2026-11-29T10:00:00.000001\n"
        "half: 2026-11-29T10:00:00.5\n"
        "nano: 2026-11-29T10:00:00.123456789\n"
        "z: 2026-12-01T15:30:12Z\n"
        "z_fraction: 2026-12-01T15:30:12.25Z\n"
        "minus3: 2026-12-01T15:30:12-03:00\n"
        "plus530: 2026-12-01T15:30:12.25+05:30\n"
        "short_offset: 2026-12-01 15:30:12 -3\n"
        "nested: {when: 2026-11-30, at: 2026-11-30 08:00:00+01:00}\n",
    ),
    (
        "containers",
        "tags: [grammar, B1]\n"
        "block:\n- one\n- 2\n"
        "nested: {when: 2026-11-30, count: 3, list: [1, [2, [3]]]}\n"
        "deep: [[2026-11-30, {when: 2026-11-29 10:00:00}]]\n"
        "ordered: !!omap [{first: 1}, {second: 2}]\n"
        "pairs: !!pairs [{x: 1}, {x: 2}]\n"
        "one_set: !!set {grammar: null}\n"
        "number_set: !!set {7: null}\n"
        "empty_set: !!set {}\n"
        "blob: !!binary aGVsbG8=\n"
        "empty_list: []\n"
        "empty_map: {}\n"
        "keys: {2026-12-01: a date, 1: a number, null: nothing, true: yes, 0.5: half,"
        " 2026-12-01 10:00:00: a time, !!binary aGk=: bytes}\n"
        "same_keys: {1: first, '1': second}\n",
    ),
    ("a list that holds itself", "looped: &x [1, *x]\n"),
    ("a mapping that holds itself", "looped: &x {n: 1, self: *x}\n"),
    ("a list past the budget", f"big: [{_ONES}]\nsmall: [1, 1]\n"),
    (
        "a mapping past the budget",
        "l: &l [" + ", ".join(["1"] * 5_000) + "]\nm: {k0: *l, k1: *l, k2: *l}\n",
    ),
    (
        "a container entered as the budget runs out",
        "deep: [[" + ", ".join(["1"] * 9_997) + "], [1, 1, 1], [1]]\n",
    ),
    ("an alias bomb", _BOMB),
    (
        "pairs past the budget",
        f"a: {{o: !!omap [{_PAIRS}]}}\nb: {{x: 1, o: !!omap [{_PAIRS}]}}\n",
    ),
    (
        "keys that print alike",
        "keys: {'None': a, null: b, 'True': c, true: d, '1': e, 1: f, 1.0: g, '2026-12-01': h,"
        " 2026-12-01: i, \"b'x'\": j, !!binary eA==: k}\n",
    ),
    (
        "bytes and sets that need quotes",
        "quote: !!binary aXQncw==\n"
        "both: !!binary aXQncyAieCI=\n"
        "raw: !!binary AP8KXA==\n"
        "empty: !!binary ''\n"
        'set_quote: !!set {"it\'s": null}\n'
        "set_both: !!set {'it''s \"x\"': null}\n"
        "set_bytes: !!set {!!binary AP8=: null}\n"
        "set_date: !!set {2026-12-01: null}\n",
    ),
]


def _jsonable(value: Any) -> Any:
    """`_json`'s answer, its integers outside 64 bits marked."""
    if isinstance(value, bool) or value is None:
        return value
    if isinstance(value, int):
        return value if -(2**63) <= value < 2**64 else {"int": str(value)}
    if isinstance(value, dict):
        assert "int" not in value or len(value) > 1
        return {key: _jsonable(inner) for key, inner in value.items()}
    if isinstance(value, list):
        return [_jsonable(inner) for inner in value]
    return value


def record_json() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []
    for name, yaml in JSON_CASES:
        parsed = _parse(f"---\n{yaml}---\nBody.\n")
        assert parsed.error is None, (name, parsed.error)
        assert parsed.properties is not None, name
        properties = {key: _json(value) for key, value in parsed.properties.items()}
        json.dumps(properties, allow_nan=False)
        cases.append({"name": name, "yaml": yaml, "properties": _jsonable(properties)})
    return cases


def _dump(golden: dict[str, Any]) -> str:
    """The golden, one case per line."""

    def block(items: list[Any]) -> str:
        lines = ",\n".join(json.dumps(item, separators=(",", ":")) for item in items)
        return "[\n" + lines + "\n]"

    parts = [f'"versions": {json.dumps(golden["versions"])}']
    parts += [f"{json.dumps(name)}: {block(golden[name])}" for name in list(golden)[1:]]
    return "{\n" + ",\n".join(parts) + "\n}\n"


def main() -> None:
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    golden: dict[str, Any] = {
        "versions": {
            "python": ".".join(str(part) for part in sys.version_info[:3]),
            "unicode": unicodedata.unidata_version,
        },
        "library_path": [record_path(raw, note) for raw in PATHS for note in (False, True)],
        "note_name": [record_name(name) for name in NAMES],
        "protection": [
            {"path": path, "kind": kind, "reasons": list(protection(PurePosixPath(path), kind))}
            for path, kind in PROTECTION
        ],
        "trash_target": [
            {
                "path": path,
                "kind": kind,
                "taken": taken,
                "target": str(trash_target(PurePosixPath(path), kind, set(taken))),
            }
            for path, kind, taken in TRASH
        ],
        "titles": [record_title(*case) for case in TITLES],
        "fold": [{"text": text, "folded": fold(text)} for text in FOLD],
        "search": [
            {"notes": [list(note) for note in SEARCH_NOTES]},
            *[record_search(query) for query in QUERIES],
        ],
        "days": record_days(),
        "when": record_when(),
        "json": record_json(),
    }
    dumped = _dump(golden)
    assert json.loads(dumped) == golden
    size = len(dumped.encode("utf-8"))
    assert size < 1000 * 1024, f"library.json would be {size} bytes"
    OUTPUT.write_text(dumped, encoding="utf-8")


if __name__ == "__main__":
    main()
