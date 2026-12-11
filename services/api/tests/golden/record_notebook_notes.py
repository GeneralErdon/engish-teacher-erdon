"""Record `notebook_notes.json`: the learning folder's paths, the session note, mistake keys and
guides as the Python api makes them (`vt_api.domain.notebook.{paths,session,mistakes,guides}`),
for `services/api/tests/notebook_notes.rs`.

Run from the repository root with the repository's virtual environment, in Paris time, then
commit both files:

    TZ=Europe/Paris .venv/bin/python -I services/api/tests/golden/record_notebook_notes.py

The sections:
- `versions`: Python's, its Unicode database's and PyYAML's.
- `slugs`: `slugify(text, fallback=...)`; `normalise_keys`: `normalise_key(raw, known)`.
- `marks`: `NFKD` without the characters `unicodedata.combining` marks; `casefolds`:
  `str.casefold()`.
- `paths`: `PurePosixPath(text)`: its `str()`, `root`, `is_absolute()`, `parts`, `name`, `stem`,
  `suffix`, `parent` and `with_name(name)` for a few names, as `[name, path, error]`: the
  path, or the `ValueError`'s text. `joins`: `PurePosixPath(left) / right`. `relations`:
  `relative_to(base)` as `relative`, or its `ValueError`'s text as `error`, and
  `PurePosixPath(base) in PurePosixPath(path).parents` as `within`. `sorted`:
  `sorted()` of the paths, and `groups`: which are `==` (and hash alike).
- `session_paths`, `exercises_paths`, `guide_paths`: the folder's file names.
- `isoformats`: `datetime.fromisoformat(text)`, the C implementation, which the api runs: `value`
  is `{"naive": [y, m, d, H, M, S, us], "offset": seconds, "offset_us": microseconds}` (the
  offsets `null` for a naive time), or `null` where it raises `ValueError`. `pure_agrees` says
  whether `_pydatetime`'s gives the same: it does not always (it refuses one byte before an
  offset, and reads a date followed by a lone separator).
- `local_times`: `naive.astimezone()` under a zone (`paris` is `Europe/Paris`, `minus_3` is the
  POSIX `ART3`; `half_west` and `lord_howe` are POSIX rules whose summer time is 30 minutes
  ahead: `AAA3BBB2:30,M3.5.0,M10.5.0/3`, west of UTC, and `LHST-10:30LHDT-11,M10.1.0,M4.1.0`,
  south of the equator; glibc applies them from 1970, so they are recorded in 2026 and at the
  range's ends), as `[y, m, d, H, M, S, us, offset seconds]`, or `null` where it raises
  (`ValueError` or `OverflowError`, which `session.py`'s `_datetime` reads as no time). Paris
  is recorded where its offsets are the EU's rules (from 1996) or Paris Mean Time, `+00:09:21`
  (before 1911-03-11), and at the range's ends.
- `notes`: `render_session_note(record, ended)`: the record is built by `ops`.
- `metas`: `read_session_meta(path, text)` under a zone: `meta`, or `null`, or `raised`: an
  exception Python let past `_load`, which `read_session_meta` does not catch (`class`, `str()`).
- `transcripts`: `transcript_for_model(text, budget)`, or `raised`, likewise.
- `key_counts`: `key_counts(metas)` over metas given as `[started, [[key, label, [examples]]]]`.
- `guides`: `render_guide(...)`.

Times are `[y, m, d, H, M, S, us, offset seconds]`; a `SessionMeta` is its fields, `attempts` as
the digits of a Python int (it may pass 64 bits).
"""

import _pydatetime  # type: ignore[import-not-found]
import json
import os
import random
import sys
import time
import unicodedata
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import date, datetime, timedelta, timezone
from pathlib import Path, PurePosixPath
from typing import Any

import yaml

from vt_api.domain.notebook.frontmatter import join_front_matter, set_keys
from vt_api.domain.notebook.guides import render_guide
from vt_api.domain.notebook.mistakes import key_counts, normalise_key
from vt_api.domain.notebook.paths import exercises_path, guide_path, session_path, slugify
from vt_api.domain.notebook.session import (
    NoteMistake,
    SessionMeta,
    SessionRecord,
    read_session_meta,
    render_session_note,
    transcript_for_model,
)
from vt_contracts.ws import CorrectionItem

OUTPUT = Path(__file__).with_name("notebook_notes.json")
MAX_BYTES = 1000 * 1024

BUENOS_AIRES = timezone(timedelta(hours=-3))
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)
ENDED = datetime(2026, 12, 1, 15, 52, 40, tzinfo=BUENOS_AIRES)
MODEL = "Anthropic \xb7 claude-sonnet-4-5"
PATH = "sessions/2026-12-01-1530.md"
ZONES = {
    "paris": "Europe/Paris",
    "minus_3": "ART3",
    "half_west": "AAA3BBB2:30,M3.5.0,M10.5.0/3",
    "lord_howe": "LHST-10:30LHDT-11,M10.1.0,M4.1.0",
}

# ---------------------------------------------------------------- slugs and text

SLUG_TEXTS: list[str] = [
    # test_notebook_paths.py
    "Gu\xeda de entrevistas",
    "Pasado simple (irregular)",
    "../../etc",
    "!!!",
    "a" * 80,
    "\xd1and\xfa \xc9PICO",
    "\uff21\uff22\uff23\u3000\uff11\uff12\uff13",
    "  --Hello,   World!--  ",
    "a" * 59 + " bcd",
    "\xbfQu\xe9 tal?",
    "A\xf1o nuevo",
    "Ping\xfcino",
    "Correcci\xf3n de errores",
    "Verbos \xabmodales\xbb",
    "PHRASAL VERBS 101",
    "..\\..\\etc",
    "/etc/passwd",
    "~/.ssh/id_rsa",
    "C:\\Windows\\System32",
    "a\x00b",
    "\u2025",
    "\uff0e\uff0e\uff0fetc",
    "%2e%2e%2fetc",
    ".hidden",
    ".tutor",
    "",
    ".",
    "..",
    "/",
    # accents, ligatures, compatibility forms
    "Cr\xe8me br\xfbl\xe9e \xe0 la fran\xe7aise",
    "\ufb01nal \ufb00ort \ufb03ce",
    "\u0152uvre \u00e6sthetic \u00df stra\u00dfe",
    "\u01c4 \u01c5 \u01c6 \u01f1",
    "\u2160\u2161\u2162 \u216b",
    "\u2460\u2461 \u2474 \u24b6\u24d0",
    "x\u00b2 + y\u00b3 = z\u2074",
    "\u00bd \u2153 \u00be",
    "\u212a\u212b \u2126",
    "\u0130stanbul \u0131\u015f\u0131k",
    "\u1e9e\u00df",
    "\u0395\u03bb\u03bb\u03b7\u03bd\u03b9\u03ba\u03ac \u03bb\u03ad\u03be\u03b5\u03b9\u03c2",
    "\u0420\u0443\u0441\u0441\u043a\u0438\u0439 \u0442\u0435\u043a\u0441\u0442",
    "\u4e2d\u6587\u6807\u9898",
    "\u65e5\u672c\u8a9e\u306e\u30bf\u30a4\u30c8\u30eb",
    "\ud55c\uad6d\uc5b4 \uc81c\ubaa9",
    "\uac00\ub098\ub2e4",
    "\u0627\u0644\u0639\u0631\u0628\u064a\u0629 \u0663\u0664",
    "\u0939\u093f\u0928\u094d\u0926\u0940",
    "Ti\u1ebfng Vi\u1ec7t c\xf3 d\u1ea5u",
    "emoji \U0001f600 party \U0001f389",
    "\U0001f600\U0001f600",
    "\U0001d400\U0001d401\U0001d402 bold",
    "\u24b6\u0336\u0301",
    "a\u0300\u0301\u0302b",
    "e\u0301 vs \u00e9",
    "\u2028line\u2029para\x85nel",
    "\t\n\r\x0b\x0c",
    "UPPER lower MiXeD",
    "dash-already-here",
    "under_score and.dot",
    "trailing---dashes---",
    "a" * 60 + "-b",
    "a" * 59 + "\u00e9" + "b" * 5,
    "\u00e9" * 70,
    "\ufb01" * 40,
    "-" * 100,
    "1234567890" * 7,
    "\u0345\u0301",
    "\u3000\u3000",
    "\ufeffbom",
    "zero\u200bwidth",
    "nbsp\u00a0here",
    "\u02b0\u1d43\u1d47",
    "\u33a1 \u2122 \u2116",
]

FALLBACKS: list[str] = ["untitled", "Notes", "Mis notas", "", "...", "mistake", "\xbf?", "\xc9PICO"]

_POOL = (
    "abcxyzABCXYZ0189 -_.,!?\xbf\xa1/\\:;'\"()[]{}#@%&*+=~`|<>"
    "\xe1\xe9\xed\xf3\xfa\xf1\xfc\xe7\xe0\xe8\xe2\xea\u0153\xe6\xdf\xd8\xf8"
    "\u0300\u0301\u0302\u0308\u0327\u0345"
    "\ufb01\ufb02\ufb00\xb2\xb3\xbd\u216b\u2170\u24b6\u2460\uff21\uff41\uff10\u3000"
    "\u4e2d\u6587\u65e5\u672c\ud55c\uad6d\u0663\u0966\u03a9\u03c9\u03c3\u03c2"
    "\U0001f600\U0001f389\U0001d400\u200b\u00a0\u2028\x85\t\n"
)


def _random_texts(seed: int, count: int) -> list[str]:
    rng = random.Random(seed)  # noqa: S311 (a fixed corpus, not a secret)
    return ["".join(rng.choice(_POOL) for _ in range(rng.randint(0, 90))) for _ in range(count)]


MARK_TEXTS: list[str] = [
    "",
    "plain ascii",
    "Cr\xe8me br\xfbl\xe9e",
    "e\u0301\u0302\u0303",
    "a\u0323\u0302",
    "a\u0302\u0323",
    "\u1ec7",
    "\uac00\ub098 \ud55c\uad6d\uc5b4",
    "\u0915\u093f\u0937",
    "\u0627\u064e\u0644\u0652",
    "\ufb01\u01c4\u2460\u00b2\uff21\u3000",
    "\u0130\u0131",
    "\u2126\u212b\u212a",
    "\u0344\u0345\u0340",
    "\u05d1\u05bc\u05b0",
    "\u0e01\u0e34\u0e48",
    "\u1100\u1161\u11a8",
    "\U0001d15e\U0001d160",
    "\u0f73\u0f75\u0f81",
    "\u2000\u2001\u2002\u200a",
    "\u00a8\u00b4\u02dc",
    "\u3099\u309a\u304c\u3071",
    "\U0001f600\U0001f3fb",
    "\u20dd\u20e3a\u20dd",
]

CASEFOLD_TEXTS: list[str] = [
    "",
    "Hello World",
    "\xdf \u1e9e STRASSE",
    "\ufb01 \ufb02 \ufb00 \ufb03 \ufb04 \ufb05 \ufb06",
    "\u0130stanbul \u0131 I",
    "\u03a3\u0391\u03a3 \u03c3\u03b1\u03c2 \u03c2",
    "\u0149 \u01f0 \u0390 \u03b0",
    "\u13a0 \uab70 \u13f0",
    "\u01c5 \u01c8 \u01cb \u01f2",
    "\u03a9 \u03c9 \u03a9 K k \xc5 \xe5",
    "\u1f88 \u1fb3 \u1ffc",
    "\u216b \u217b \u24b6 \u24d0",
    "\uff21\uff22\uff23 \uff41\uff42\uff43",
    "\u10a0 \u2d00",
    "\U00010400 \U00010428 \U0001e900 \U0001e922",
    "\u1e9e \xdf \u017f \ufb05",
    "\u01c4 \u01c6",
    "\u03b0 \u03d0 \u03d1 \u03d5 \u03d6 \u03f0 \u03f1 \u03f5",
    "\u2c00 \u2c30",
    "\ua640 \ua641",
    "\U0001e900 \U0001e922",
    "CAF\xc9 caf\xe9 CAFE\u0301",
]

# ---------------------------------------------------------------- paths

PATH_TEXTS: list[str] = [
    "",
    ".",
    "./",
    "./a/",
    "a",
    "a/",
    "a/b",
    "a//b",
    "a/./b",
    "a/../b",
    "..",
    "../a",
    "a/..",
    "/",
    "//",
    "///",
    "////",
    "/a",
    "//a",
    "///a",
    "//a/b",
    "/./a",
    "//.",
    "sessions/2026-12-01-1530.md",
    ".tutor/state.json",
    "guides/guia/talking.md",
    "a.tar.gz",
    "a.",
    "a..",
    ".a",
    ".a.",
    "..a",
    "...",
    ".hidden.md",
    "a b",
    "a-b",
    "a/b c",
    "a\\b",
    "\xe9/\xf1.md",
    "\u4e2d\u6587/\u6807\u9898.md",
    "a/b/c/d.e",
    "a/./../b/.",
    "x/",
    "  ",
    "a\u2028b",
]

WITH_NAMES: list[str] = ["x.md", "..", "", ".", "a/b", "e.d"]

JOINS: list[tuple[str, str]] = [
    ("a", "b"),
    ("a", "/b"),
    ("a", ""),
    ("a", ".."),
    ("a", "//b"),
    (".", "b"),
    ("", "b"),
    ("/", "b"),
    ("//", "b"),
    ("a/b", "c/d"),
    ("a", "./b/"),
    ("sessions", "2026-12-01-1530.md"),
]

RELATIONS: list[tuple[str, str]] = [
    ("a/b", "a"),
    ("a/b", "."),
    ("a/b", ""),
    ("a", "a"),
    ("a", "."),
    (".", "."),
    ("a/b/c", "a/b"),
    ("a/b/c", "a"),
    ("a/bc", "a/b"),
    ("ab", "a"),
    ("/a", "/"),
    ("/a/b", "/a"),
    ("/a", "a"),
    ("a", "/a"),
    ("//a", "/"),
    ("//a", "//"),
    ("a/../b", "a"),
    ("a/../b", "a/.."),
    ("..", "."),
    ("../a", ".."),
    ("sessions/2026-12-01-1530.md", "sessions"),
    ("guides/a/b.md", "guides"),
    ("guides", "guides/a"),
]

# ---------------------------------------------------------------- times

ISO_TEXTS: list[str] = [
    "2026-12-01",
    "2026-12-01T15:30:12-03:00",
    "2026-12-01T15:30:12",
    "2026-12-01 15:30:12",
    "2026-12-01T15:30",
    "2026-12-01T15",
    "2026-12-01T15:30:12.5",
    "2026-12-01T15:30:12.123456",
    "2026-12-01T15:30:12.1234567",
    "2026-12-01T15:30:12.123",
    "2026-12-01T15:30:12,5",
    "2026-12-01T15:30:12Z",
    "2026-12-01T15:30:12z",
    "2026-12-01T15:30:12+00:00",
    "2026-12-01T15:30:12-00:00",
    "2026-12-01T15:30:12+05:45",
    "2026-12-01T15:30:12+0545",
    "2026-12-01T15:30:12+05",
    "2026-12-01T15:30:12+05:30:15",
    "2026-12-01T15:30:12+053015",
    "2026-12-01T15:30:12+23:59",
    "2026-12-01T15:30:12+24:00",
    "2026-12-01T15:30:12-23:59:59",
    "2026-12-01T15:30:12+5:30",
    "2026-12-01T15:30:12 +05:00",
    "2026-12-01T24:00:00",
    "2026-12-01T24:00",
    "2026-12-31T24:00:00",
    "9999-12-31T24:00:00",
    "2026-12-01T24:00:01",
    "2026-12-01T23:59:60",
    "2026-12-01T25:00",
    "2026-12-01T15:60",
    "20261201",
    "20261201T153012",
    "20261201T1530",
    "2026-12-01T153012",
    "20261201T15:30:12",
    "2026-W49",
    "2026-W49-2",
    "2026W492",
    "2026-W53-1",
    "2020-W53-7",
    "2026-W00-1",
    "2026-W49-8",
    "2026-335",
    "2026-12",
    "202612",
    "2026",
    "2026-12-1",
    "2026-1-01",
    "2026-02-29",
    "2024-02-29",
    "2026-13-01",
    "2026-00-10",
    "2026-12-00",
    "0000-01-01",
    "0001-01-01",
    "9999-12-31",
    "9999-12-31T23:59:59.999999",
    "+2026-12-01",
    "-2026-12-01",
    " 2026-12-01",
    "2026-12-01 ",
    "2026-12-01\n",
    "2026-12-01T",
    "2026-12-01 ",
    "2026-12-01t15:30",
    "2026-12-01x15:30",
    "2026-12-01\u00e915:30",
    "2026-12-01T15:30:12.",
    "2026-12-01T15:30:12.+01:00",
    "2026-12-01T15:30:12+01:00:00.5",
    "2026-12-01T15:30:12-01:00:00.000001",
    "2026-12-01T15:30:12.5Z",
    "2026-12-01T15:30Z",
    "2026-12-01T15Z",
    "2026-12-01T15:30:12+01:00Z",
    "2026-12-01T15:30:12[Europe/Paris]",
    "\uff12\uff10\uff12\uff16-12-01",
    "\u0662\u0660\u0662\u0666-12-01",
    "2026-12-01T15:30:12.000000",
    "2026-12-01T00:00:00",
    "",
    "yesterday",
    "42",
    "2026-12-01T15:30:12-03",
    "2026-12-01T15:30:12-0300",
    "2026-12-01T15:3",
    "2026-12-01T1530",
    "2026-12-01T15:3012",
    "2026-12-01T15:30:12.1234567891234",
    # the C parser: one byte of anything before an offset, none after a date
    "2026-12-01T15:30:12 +05:00",
    "2026-12-01T15:30:12  +05:00",
    "2026-12-01T15:30:12\t+05:00",
    "2026-12-01T15:30:12\n+05:00",
    "2026-12-01T15:30:12\x1c+05:00",
    "2026-12-01T15:30:12x+05:00",
    "2026-12-01T15:30x+05:00",
    "2026-12-01T15x+05:00",
    "2026-12-01T15:30:12 Z",
    "2026-12-01T15:30:12 -03",
    "2026-12-01T15:30:12\u3000+05:00",
    "2026-12-01T15:30:12\u00e9+05:00",
    "2026-12-01T15:30:12\x85+05:00",
    "2026-12-01T15:30:12.5 +05:00",
    "2026-12-01T15:30:12 ",
    "2026-12-01T15:30:12 +05:00 ",
    "20261201T153012 +0100",
    "2026-12-01_15:30",
    "2026-12-01 15:30",
    "2026-12-0115:30",
    "2026-12-01T15:30:12+05:00x",
    "2026-12-01T15:30:12+05:0",
    "2026-12-01T15:30:12+5",
    "2026-12-01T15:30:12.123456+05:00",
    "2026-12-01T15:30:12,123456Z",
    "2026-12-01T15:30:12:13",
    "2026-12-01T1530:12",
    "2026-12-01T15:3012",
    "2026-12-01T153",
    "2026-12-01T15.5",
    "2026-12-01T15:30.5",
    "2026-W49-2T15:30",
    "2026W49T15:30",
    "2026-W492",
    # hour 24: the next day, within months 1 to 12 only
    "2026-00-00T24:00",
    "20260000T24:00:00+0530",
    "2026-00-15T24:00",
    "2026-00-00T23:00",
    "2026-12-00T24:00",
    "2026-01-00T24:00",
    "2026-01-00T24:00:01",
    "2026-13-00T24:00",
    "2026-13-01T24:00",
    "0000-12-31T24:00",
    "0000-01-00T24:00",
    "2024-02-29T24:00",
    "2026-02-29T24:00",
    "2026-12-32T24:00",
]

# Paris from 1996 (the EU's rules since), in Paris Mean Time (before 1911-03-11), and at the
# range's ends.
PARIS_TIMES: list[tuple[int, ...]] = [
    (2026, 12, 1, 15, 30, 12),
    (2026, 7, 1, 12, 0),
    (2026, 3, 29, 1, 59, 59, 999999),
    (2026, 3, 29, 2, 0),
    (2026, 3, 29, 2, 30),
    (2026, 3, 29, 2, 59, 59, 999999),
    (2026, 3, 29, 3, 0),
    (2026, 3, 29, 0, 0),
    (2026, 10, 25, 1, 59, 59),
    (2026, 10, 25, 2, 0),
    (2026, 10, 25, 2, 30),
    (2026, 10, 25, 2, 59, 59, 999999),
    (2026, 10, 25, 3, 0),
    (2026, 10, 25, 0, 0),
    (2024, 3, 31, 2, 15),
    (2024, 10, 27, 2, 15),
    (1996, 3, 31, 2, 30),
    (1996, 10, 27, 2, 30),
    (2038, 3, 28, 2, 30),
    (2038, 1, 19, 4, 14, 8),
    (2100, 3, 28, 2, 30),
    (2100, 10, 31, 2, 30),
    (9999, 3, 28, 2, 30),
    (9999, 12, 30, 23, 59, 59, 999999),
    (9999, 12, 30, 0, 0),
    (9999, 12, 31, 0, 0),
    (9999, 12, 31, 23, 59),
    (1, 1, 1, 0, 0),
    (1, 1, 1, 23, 59, 59),
    (1, 1, 2, 0, 0),
    (1, 1, 2, 0, 9, 20),
    (1, 1, 2, 12, 0),
    (1, 6, 15, 12, 0),
    (1900, 1, 1, 0, 0),
    (1911, 1, 1, 12, 0),
]

MINUS_3_TIMES: list[tuple[int, ...]] = [
    (2026, 12, 1, 15, 30, 12),
    (2026, 12, 1, 0, 0),
    (2026, 3, 29, 2, 30),
    (1, 1, 1, 0, 0),
    (1, 1, 1, 23, 59),
    (1, 1, 2, 0, 0),
    (9999, 12, 30, 23, 59),
    (9999, 12, 31, 0, 0),
    (9999, 12, 31, 23, 59),
]

# Summer time 30 minutes ahead, west of UTC: the gap on 2026-03-29 from 02:00 to 02:30, the
# overlap on 2026-10-25 from 02:30 to 03:00.
HALF_WEST_TIMES: list[tuple[int, ...]] = [
    (2026, 3, 29, 1, 59, 59),
    (2026, 3, 29, 2, 0),
    (2026, 3, 29, 2, 15),
    (2026, 3, 29, 2, 29, 59, 999999),
    (2026, 3, 29, 2, 30),
    (2026, 10, 25, 2, 29, 59),
    (2026, 10, 25, 2, 30),
    (2026, 10, 25, 2, 45),
    (2026, 10, 25, 2, 59, 59, 999999),
    (2026, 10, 25, 3, 0),
    (2026, 7, 1, 12, 0),
    (2026, 12, 1, 12, 0),
    (1, 1, 1, 12, 0),
    (9999, 12, 31, 12, 0),
]

# Summer time 30 minutes ahead, south of the equator: the overlap on 2026-04-05 from 01:30 to
# 02:00, the gap on 2026-10-04 from 02:00 to 02:30.
LORD_HOWE_TIMES: list[tuple[int, ...]] = [
    (2026, 4, 5, 1, 29, 59),
    (2026, 4, 5, 1, 30),
    (2026, 4, 5, 1, 45),
    (2026, 4, 5, 2, 0),
    (2026, 10, 4, 1, 59, 59),
    (2026, 10, 4, 2, 0),
    (2026, 10, 4, 2, 15),
    (2026, 10, 4, 2, 30),
    (2026, 1, 15, 12, 0),
    (2026, 7, 1, 12, 0),
    (2026, 12, 31, 23, 59),
    (1, 1, 1, 12, 0),
    (9999, 12, 31, 12, 0),
]


@contextmanager
def _zone(name: str) -> Iterator[None]:
    saved = os.environ.get("TZ")
    os.environ["TZ"] = ZONES[name]
    time.tzset()
    try:
        yield
    finally:
        if saved is None:
            del os.environ["TZ"]
        else:
            os.environ["TZ"] = saved
        time.tzset()


def _aware(value: datetime) -> list[int]:
    offset = value.utcoffset()
    assert offset is not None
    assert offset.microseconds == 0, value
    return [
        value.year,
        value.month,
        value.day,
        value.hour,
        value.minute,
        value.second,
        value.microsecond,
        int(offset.total_seconds()),
    ]


def _naive(value: datetime) -> list[int]:
    return [
        value.year,
        value.month,
        value.day,
        value.hour,
        value.minute,
        value.second,
        value.microsecond,
    ]


def _isoformat(text: str) -> dict[str, object]:
    """The C `fromisoformat`, which the api runs; `pure_agrees` says whether `_pydatetime`'s
    accepts the same strings and reads them alike (it does not always)."""
    try:
        value: datetime | None = datetime.fromisoformat(text)
    except ValueError:
        value = None
    try:
        pure = _pydatetime.datetime.fromisoformat(text).isoformat()
    except ValueError:
        pure = None
    agrees = pure == (None if value is None else value.isoformat())
    if value is None:
        return {"value": None, "pure_agrees": agrees}
    offset = value.utcoffset()
    return {
        "value": {
            "naive": _naive(value),
            "offset": None if offset is None else int(offset.total_seconds()),
            "offset_us": None if offset is None else offset // timedelta(microseconds=1),
        },
        "pure_agrees": agrees,
    }


def _local(fields: tuple[int, ...]) -> list[int] | None:
    try:
        return _aware(datetime(*fields).astimezone())  # type: ignore[arg-type]
    except ValueError, OverflowError:
        return None


# ---------------------------------------------------------------- the session note

GOED = ["goed", "went", "grammar", "Irregular past: go \u2192 went."]
A_INTERVIEW = ["a interview", "an interview", "grammar", "*an* before a vowel sound."]


def _record_ops() -> list[list[object]]:
    """test_notebook_session.py's `_record()`."""
    return [
        ["learner", "t1", "Yesterday I goed to a interview.", "text"],
        ["tutor", "t1", "That sounds exciting! How did it go?", False],
        ["correction", "t1", "Yesterday I went to an interview.", [GOED, A_INTERVIEW]],
        ["learner", "t2", "It go very well, they ask me about", "voice"],
        ["tutor", "t2", "Tell me more about", True],
        ["learner", "t3", "Sorry, I have to go", "text"],
    ]


def _time(fields: list[int]) -> datetime:
    year, month, day, hour, minute, second, micro, offset = fields
    zone = timezone(timedelta(seconds=offset))
    return datetime(year, month, day, hour, minute, second, micro, tzinfo=zone)


STARTED_FIELDS = _aware(STARTED)
ENDED_FIELDS = _aware(ENDED)

NOTE_CASES: list[dict[str, Any]] = [
    {"name": "the record of test_notebook_session", "ops": _record_ops()},
    {"name": "no turns", "ops": []},
    {"name": "one voice turn", "ops": [["learner", "t1", "Hello", "voice"]], "level": "C1"},
    {
        "name": "model and learner text that look like YAML",
        "model": "evil: true\n---\ntype: guide",
        "level": "B2",
        "ops": [["learner", "t1", "---\ntype: guide\n---", "text"]],
    },
    {
        "name": "a correction before the reply",
        "ops": [
            ["learner", "t1", "I goed home.", "text"],
            ["correction", "t1", "I went home.", [GOED]],
            ["tutor", "t1", "Nice!", False],
        ],
    },
    {
        "name": "a correction with nothing to fix",
        "ops": [
            ["learner", "t1", "I went home.", "text"],
            ["tutor", "t1", "Nice!", False],
            ["correction", "t1", "I went home.", []],
        ],
    },
    {
        "name": "an interrupted empty reply",
        "ops": [["learner", "t1", "Hello", "voice"], ["tutor", "t1", "", True]],
    },
    {
        "name": "replies to unknown turns",
        "ops": [
            *_record_ops(),
            ["tutor", "t9", "A reply to nothing", False],
            ["correction", "t9", "A correction of nothing", [GOED]],
        ],
    },
    {
        "name": "microseconds dropped",
        "started": [2026, 12, 1, 15, 30, 12, 345678, -10800],
        "ended": [2026, 12, 1, 15, 52, 40, 999999, -10800],
        "ops": [["learner", "t1", "Hello", "text"]],
    },
    {
        "name": "offsets of every shape",
        "started": [2026, 12, 1, 15, 30, 12, 0, 20700],
        "ended": [2026, 12, 1, 23, 59, 59, 1, -1800],
        "ops": [["learner", "t1", "Namaste", "text"]],
    },
    {
        "name": "utc and an offset with seconds",
        "started": [2026, 12, 1, 15, 30, 12, 0, 0],
        "ended": [2026, 12, 1, 16, 0, 0, 0, 3630],
        "ops": [],
    },
    {
        "name": "dollars, markdown and quotes",
        "ops": [
            ["learner", "t1", "It costs $5 \u2014 or $$10? `code` *bold* _it_ 'q' \"dq\"", "text"],
            ["tutor", "t1", "> quoted\n# heading\n- item\n| table |", False],
            [
                "correction",
                "t1",
                "It costs $5.",
                [["$$10", "$10", "spelling", "One `$` is enough: **$10**."]],
            ],
        ],
    },
    {
        "name": "line breaks of every kind in the text",
        "ops": [
            ["learner", "t1", "one\r\ntwo\rthree\x85four\u2028five\u2029six\x0bseven", "voice"],
            ["tutor", "t1", "tab\there\nand\x0cform feed", True],
        ],
    },
    {
        "name": "a model name that YAML must quote or fold",
        "model": "x" * 30 + " " + "y" * 30 + " " + "z" * 30 + " \xb7 " + "w" * 40,
        "ops": [],
    },
    {
        "name": "a model name with control characters and a bom",
        "model": "model\u200b\ufeff\x85\u2028\ttab",
        "ops": [],
    },
    {
        "name": "a model name that reads as other types",
        "model": "null",
        "level": "A1",
        "ops": [],
    },
    {"name": "a numeric model name", "model": "0x10", "level": "A2", "ops": []},
    {"name": "an empty model name", "model": "", "level": "C2", "ops": []},
    {"name": "a model name with spaces around", "model": "  spaced  ", "ops": []},
    {
        "name": "every correction kind",
        "ops": [
            ["learner", "t1", "Their is a mistake.", "text"],
            [
                "correction",
                "t1",
                "There is a mistake.",
                [
                    ["Their", "There", "grammar", "g"],
                    ["mistake", "error", "vocabulary", "v"],
                    ["Thier", "Their", "spelling", "s"],
                    ["is a", "is one", "naturalness", "n"],
                ],
            ],
            ["tutor", "t1", "", False],
        ],
    },
    {
        "name": "a repeated turn id",
        "ops": [
            ["learner", "t1", "first", "text"],
            ["tutor", "t1", "reply", True],
            ["learner", "t2", "second", "voice"],
            ["learner", "t1", "again", "voice"],
        ],
    },
    {
        "name": "non-ascii and astral text",
        "model": "Modelo \xb7 espa\xf1ol \xf1 \U0001f600",
        "ops": [
            ["learner", "t1", "\xbfQu\xe9 tal? \U0001f600 \u4e2d\u6587", "text"],
            ["tutor", "t1", "Tr\xe8s bien \u2014 \u0645\u0631\u062d\u0628\u0627", False],
        ],
    },
]


def _build_record(case: dict[str, Any]) -> tuple[SessionRecord, datetime]:
    record = SessionRecord(
        started=_time(case.get("started", STARTED_FIELDS)),
        level=case.get("level", "B1"),
        conversation_model=case.get("model", MODEL),
    )
    for op in case["ops"]:
        if op[0] == "learner":
            record.learner(op[1], op[2], op[3])
        elif op[0] == "tutor":
            record.tutor(op[1], op[2], interrupted=op[3])
        else:
            items = [
                CorrectionItem(original=a, suggestion=b, kind=c, explanation=d)
                for a, b, c, d in op[3]
            ]
            record.correction(op[1], op[2], items)
    return record, _time(case.get("ended", ENDED_FIELDS))


def record_notes() -> list[dict[str, Any]]:
    recorded = []
    for case in NOTE_CASES:
        record, ended = _build_record(case)
        recorded.append(
            {
                "name": case["name"],
                "started": case.get("started", STARTED_FIELDS),
                "level": case.get("level", "B1"),
                "model": case.get("model", MODEL),
                "ops": case["ops"],
                "ended": case.get("ended", ENDED_FIELDS),
                "text": render_session_note(record, ended),
            }
        )
    return recorded


# ---------------------------------------------------------------- reading notes back


def _fresh() -> str:
    record, ended = _build_record({"ops": _record_ops()})
    return render_session_note(record, ended)


def _completed(updates: dict[str, object]) -> str:
    return set_keys(_fresh(), updates)


def _started(value: str) -> str:
    return f"---\ntype: session\nstarted: {value}\nnotes: pending\n---\n\n## Conversation\n"


def _ended(line: str) -> str:
    return (
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\n"
        f"{line}notes: pending\n---\n\n## Conversation\n"
    )


AGENT_UPDATES = {
    "notes": "done",
    "notes_attempts": 1,
    "notes_error": None,
    "title": "Practising a job interview",
    "summary": "Hablaste de una entrevista de trabajo.",
    "topic": "job-interview",
    "mistakes": [
        {
            "key": "past-simple-irregular",
            "label": "Irregular past simple",
            "examples": ["I goed \u2192 I went", "they ask \u2192 they asked"],
        },
        {"key": "articles", "label": "Articles", "examples": ["a interview \u2192 an"]},
    ],
    "vocabulary": [{"term": "to be in charge of", "meaning": "ser responsable de", "example": "x"}],
    "requests": ["ejercicios de phrasal verbs"],
}

# Under both zones: what a zone changes is read with it.
META_TEXTS: list[tuple[str, str]] = [
    ("a fresh note", _fresh()),
    ("the agent's keys", _completed(AGENT_UPDATES)),
    ("a guide", join_front_matter({"type": "guide", "title": "Interviews"}, "\nBody\n")),
    ("no front matter", "No front matter at all.\n"),
    ("broken front matter", "---\ntype: session\nstarted: [2026-12-01}\n---\n\n## Conversation\n"),
    ("unquoted dates", _started("2026-12-01T15:30:12-03:00")),
    ("badly typed title and summary", _completed({"title": ["not", "a"], "summary": {"a": 1}})),
    ("text mistakes and mapped requests", _completed({"mistakes": "past", "requests": {"a": "b"}})),
    ("numbers for lists", _completed({"mistakes": 42, "requests": 7})),
    ("attempts as text", _completed({"notes_attempts": "many"})),
    ("an unknown agent key", _completed({"unknown_agent_key": [1, 2, 3]})),
    (
        "requests that are not strings",
        _completed({"requests": ["phrasal verbs", 1, None, {"text": "x"}, ["y"], "a poem"]}),
    ),
    (
        "what can be kept of each mistake",
        _completed(
            {
                "mistakes": [
                    {"key": "articles", "label": "Articles", "examples": ["a \u2192 an", 3, None]},
                    {"label": "No key"},
                    {"key": "", "label": "Empty key"},
                    "past simple",
                    {"key": "past-simple-irregular"},
                    {"key": "prepositions", "label": 5, "examples": "in \u2192 on"},
                ]
            }
        ),
    ),
    ("notes Done", _completed({"notes": "Done"})),
    ("notes true", _completed({"notes": True})),
    ("notes null", _completed({"notes": None})),
    ("attempts true", _completed({"notes_attempts": True})),
    ("attempts 2.5", _completed({"notes_attempts": 2.5})),
    ("done and 3 attempts", _completed({"notes": "done", "notes_attempts": 3})),
    ("negative attempts", _completed({"notes_attempts": -4})),
    ("attempts past 64 bits", _completed({"notes_attempts": 2**70})),
    ("attempts at the 64-bit edge", _completed({"notes_attempts": 2**63 - 1})),
    ("attempts past the 64-bit edge", _completed({"notes_attempts": -(2**63) - 1})),
    ("attempts in hex", "---\ntype: session\nstarted: 2026-12-01\nnotes_attempts: 0x10\n---\n"),
    ("empty", "---\n---\n\n## Conversation\n"),
    ("no start", "---\ntype: session\n---\n"),
    ("a start that is no date", _started("yesterday")),
    ("a start that is a number", _started("42")),
    (
        "type capitalised",
        "---\ntype: Session\nstarted: '2026-12-01T15:30:12-03:00'\n---\n",
    ),
    ("a list", "---\n- type: session\n---\n"),
    ("saved with crlf", _fresh().replace("\n", "\r\n")),
    ("a naive yaml timestamp", _started("2026-12-01T15:30:12")),
    ("a quoted naive start", _started("'2026-12-01T15:30:12'")),
    ("a space-separated start", _started("2026-12-01 15:30:12")),
    ("a start with no seconds", _started("'2026-12-01T15:30'")),
    ("a date-only start", _started("2026-12-01")),
    ("a quoted date-only start", _started("'2026-12-01'")),
    ("a start in utc", _started("'2026-12-01T16:00:00+00:00'")),
    ("a start on 0001-01-01", _started("0001-01-01")),
    ("a start on 9999-12-31", _started("9999-12-31")),
    ("a quoted start on 0001-01-01", _started("'0001-01-01T00:00:00'")),
    ("a quoted start on 9999-12-31", _started("'9999-12-31T23:59'")),
    ("a start on 9999-12-30", _started("'9999-12-30T23:59'")),
    ("a start at 24:00", _started("'2026-12-01T24:00:00'")),
    ("a start as a week date", _started("'2026-W49-2'")),
    ("a start with spaces around", _started("' 2026-12-01T15:30:12-03:00'")),
    ("a start in the basic format", _started("'20261201T153012Z'")),
    ("a start with a yaml offset of one digit", _started("2026-12-01 15:30:12 +5")),
    ("a start with a fraction of seven digits", _started("2026-12-01 15:30:12.1234567")),
    ("a binary type", "---\ntype: !!binary c2Vzc2lvbg==\nstarted: 2026-12-01\n---\n"),
    ("a binary start", "---\ntype: session\nstarted: !!binary MjAyNg==\n---\n"),
    ("the end of a fresh note", _fresh()),
    ("an unquoted end", _ended("ended: 2026-12-01T15:52:40-03:00\n")),
    ("a quoted end", _ended("ended: '2026-12-01T15:52:40-03:00'\n")),
    ("no end", _ended("")),
    ("an end in words", _ended("ended: soon\n")),
    ("an end as a number", _ended("ended: 42\n")),
    ("an end as a list", _ended("ended: [2026-12-01]\n")),
    ("a null end", _ended("ended: null\n")),
    ("an empty end", _ended("ended: ''\n")),
    ("an end as a mapping", _ended("ended: {at: '2026-12-01T15:52:40-03:00'}\n")),
    ("a naive end", _ended("ended: 2026-12-01T15:52:40\n")),
    ("a quoted naive end", _ended("ended: '2026-12-01T15:52:40'\n")),
    ("a date-only end", _ended("ended: 2026-12-01\n")),
    ("an end on 0001-01-01", _ended("ended: 0001-01-01\n")),
    ("an end on 9999-12-31", _ended("ended: '9999-12-31T23:59'\n")),
    (
        "keys written by hand",
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\nmistakes:\n"
        "  - key: Past Simple\n    label: Past simple\n    examples: [I goed]\n"
        "  - key: '  Art\xedculos  '\n  - key: \xbf?\n    label: Nothing\n"
        '  - key: "\\x1c\\x1d"\n  - key: "\\u3000"\n  - key: 12\n'
        "  - {key: '../../etc', label: '', examples: [a, a, 1]}\n---\n",
    ),
    (
        "a mistake list holding pairs",
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\n"
        "mistakes: !!omap [{key: a}]\nrequests: !!omap [{a: b}]\n---\n",
    ),
    (
        "a set of requests",
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\nrequests: !!set {a, b}\n---\n",
    ),
    (
        "title and summary of other types",
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\ntitle: 2026-12-01\n"
        "summary: !!binary aGk=\n---\n",
    ),
    (
        "a summary in a block scalar",
        "---\ntype: session\nstarted: '2026-12-01T15:30:12-03:00'\ntitle: ''\n"
        "summary: |\n  Line one.\n  Line two.\n---\n",
    ),
    ("a bom before the fence", "\ufeff" + _fresh()),
    ("a fence with trailing spaces", _fresh().replace("---\n", "--- \n", 1)),
    # Python lets these escape `_load`: `read_session_meta` does not catch them.
    ("a start on 2026-02-30", _started("2026-02-30")),
    ("a bool tag on maybe", "---\ntype: session\nstarted: 2026-12-01\nnotes: !!bool maybe\n---\n"),
    ("an int tag on x", "---\ntype: session\nstarted: 2026-12-01\nnotes_attempts: !!int x\n---\n"),
]

# Paris only: the gap, the overlap and the days around them.
PARIS_META_TEXTS: list[tuple[str, str]] = [
    ("a start in the spring gap", _started("2026-03-29T02:30:00")),
    ("a quoted start in the spring gap", _started("'2026-03-29T02:30'")),
    ("a start just before the spring gap", _started("2026-03-29 01:59:59")),
    ("a start at the end of the spring gap", _started("'2026-03-29T03:00'")),
    ("a start in the autumn overlap", _started("2026-10-25T02:30:00")),
    ("a quoted start in the autumn overlap", _started("'2026-10-25T02:30'")),
    ("a start after the autumn overlap", _started("'2026-10-25T03:00'")),
    ("a date-only start on the spring day", _started("2026-03-29")),
    ("a date-only start on the autumn day", _started("'2026-10-25'")),
    ("a start in summer time", _started("'2026-07-01T12:00'")),
    ("an end in the spring gap", _ended("ended: 2026-03-29T02:30:00\n")),
    ("an end in the autumn overlap", _ended("ended: '2026-10-25T02:30'\n")),
    ("an end on 9999-12-30", _ended("ended: '9999-12-30T23:59'\n")),
]


def _meta(value: SessionMeta) -> dict[str, object]:
    assert isinstance(value.attempts, int)
    return {
        "path": str(value.path),
        "started": _aware(value.started),
        "notes": value.notes,
        "attempts": str(value.attempts),
        "title": value.title,
        "summary": value.summary,
        "mistakes": [[m.key, m.label, list(m.examples)] for m in value.mistakes],
        "requests": list(value.requests),
        "ended": None if value.ended is None else _aware(value.ended),
    }


def _raised(error: BaseException) -> dict[str, str]:
    assert not isinstance(error, yaml.YAMLError), error
    return {"class": type(error).__name__, "str": str(error)}


def record_metas() -> list[dict[str, Any]]:
    recorded: list[dict[str, Any]] = []
    cases = [("paris", name, text) for name, text in META_TEXTS + PARIS_META_TEXTS]
    cases += [("minus_3", name, text) for name, text in META_TEXTS]
    for zone, name, text in cases:
        with _zone(zone):
            try:
                meta = read_session_meta(PurePosixPath(PATH), text)
                raised = None
            except Exception as error:  # what escapes `_load`
                meta, raised = None, _raised(error)
        recorded.append(
            {
                "name": name,
                "zone": zone,
                "path": PATH,
                "text": text,
                "meta": None if meta is None else _meta(meta),
                "raised": raised,
            }
        )
    return recorded


# ---------------------------------------------------------------- transcripts


def _long_body(size: int) -> str:
    body = "".join(f"**You:** line {i}\n\n" for i in range(size))
    return body[:size]


TRANSCRIPT_CASES: list[tuple[str, str, int]] = [
    ("the fresh note", _fresh(), 10_000),
    ("at the budget", join_front_matter({"type": "session"}, _long_body(1_000)), 1_000),
    ("one over the budget", join_front_matter({"type": "session"}, _long_body(1_001)), 1_000),
    (
        "budget 1000",
        join_front_matter({"type": "session", "notes": "pending"}, _long_body(3000)),
        1000,
    ),
    (
        "budget 999",
        join_front_matter({"type": "session", "notes": "pending"}, _long_body(3000)),
        999,
    ),
    ("budget 1", join_front_matter({"type": "session"}, _long_body(100)), 1),
    ("budget 0", join_front_matter({"type": "session"}, _long_body(100)), 0),
    ("budget 2", join_front_matter({"type": "session"}, _long_body(100)), 2),
    ("budget 0 of an empty body", join_front_matter({"type": "session"}, ""), 0),
    ("broken front matter", "---\ntitle: [a}\n---\n\n## Conversation\n\n**You:** Hi\n\n", 10_000),
    ("broken front matter over the budget", "---\ntitle: [a}\n---\n" + "x" * 50, 20),
    ("no front matter", "**You:** Hi\n", 10_000),
    ("no front matter over the budget", "**You:** " + "\xe9\U0001f600" * 40, 21),
    ("astral characters counted once", "---\na: 1\n---\n" + "\U0001f600" * 30 + "x" * 30, 31),
    ("a closing fence missing", "---\na: 1\nbody " * 10, 15),
    ("crlf", _fresh().replace("\n", "\r\n"), 10_000),
    ("crlf over the budget", _fresh().replace("\n", "\r\n"), 101),
    ("a front matter that is a list", "---\n- a\n---\nbody text here", 6),
    ("escapes `_load`", "---\nstarted: 2026-02-30\n---\nbody", 100),
]


def record_transcripts() -> list[dict[str, Any]]:
    recorded = []
    for name, text, budget in TRANSCRIPT_CASES:
        try:
            result, raised = transcript_for_model(text, budget), None
        except Exception as error:
            result, raised = None, _raised(error)
        recorded.append(
            {"name": name, "text": text, "budget": budget, "result": result, "raised": raised}
        )
    return recorded


# ---------------------------------------------------------------- mistakes

PAST = "past-simple-irregular"
_BA = -10800

KEY_COUNT_CASES: list[tuple[str, list[list[Any]]]] = [
    ("nothing", []),
    (
        "notes with no mistakes",
        [[[2026, 12, 1, 15, 30, 0, 0, _BA], []], [[2026, 12, 2, 15, 30, 0, 0, _BA], []]],
    ),
    (
        "test_notebook_mistakes FIRST SECOND THIRD",
        [
            [
                [2026, 12, 1, 15, 30, 0, 0, _BA],
                [
                    [PAST, "Past simple (irregular)", ["I goed \u2192 I went"]],
                    ["articles", "Articles", ["a interview \u2192 an interview"]],
                    [PAST, "Past simple (irregular)", ["I seed \u2192 I saw"]],
                ],
            ],
            [
                [2026, 12, 2, 15, 30, 0, 0, _BA],
                [[PAST, "Irregular past", ["I buyed \u2192 I bought"]]],
            ],
            [
                [2026, 12, 3, 15, 30, 0, 0, _BA],
                [[PAST, "Irregular past simple", ["I thinked \u2192 I thought"]]],
            ],
        ],
    ),
    (
        "the same, out of order",
        [
            [
                [2026, 12, 3, 15, 30, 0, 0, _BA],
                [[PAST, "Irregular past simple", ["I thinked \u2192 I thought"]]],
            ],
            [
                [2026, 12, 1, 15, 30, 0, 0, _BA],
                [
                    [PAST, "Past simple (irregular)", ["I goed \u2192 I went"]],
                    ["articles", "Articles", ["a interview \u2192 an interview"]],
                    [PAST, "Past simple (irregular)", ["I seed \u2192 I saw"]],
                ],
            ],
            [
                [2026, 12, 2, 15, 30, 0, 0, _BA],
                [[PAST, "Irregular past", ["I buyed \u2192 I bought"]]],
            ],
        ],
    ),
    (
        "one instant in two offsets keeps the given order",
        [
            [[2026, 12, 1, 18, 30, 0, 0, 0], [["k", "Label UTC", ["u"]]]],
            [[2026, 12, 1, 15, 30, 0, 0, _BA], [["k", "Label -3", ["b"]]]],
            [[2026, 12, 1, 19, 30, 0, 0, 3600], [["k", "Label +1", ["p"]]]],
        ],
    ),
    (
        "duplicate examples in one mistake",
        [[[2026, 12, 1, 0, 0, 0, 0, 0], [["k", "K", ["x", "x", "y", "x", "z", "w"]]]]],
    ),
    (
        "examples across notes, the last three",
        [
            [[2026, 12, 1, 0, 0, 0, 0, 0], [["k", "K", ["a", "b"]]]],
            [[2026, 12, 2, 0, 0, 0, 0, 0], [["k", "K", ["c", "a", "d"]]]],
            [[2026, 12, 3, 0, 0, 0, 0, 0], [["k", "K", ["e", "b"]]]],
        ],
    ),
    (
        "keys sorted by sessions then code point",
        [
            [
                [2026, 12, 1, 0, 0, 0, 0, 0],
                [
                    ["b", "B", []],
                    ["a", "A", []],
                    ["\xe9", "E", []],
                    ["Z", "Z", []],
                    ["a-b", "AB", []],
                ],
            ],
            [
                [2026, 12, 2, 0, 0, 0, 0, 0],
                [["\xe9", "E2", []], ["a b", "A B", []], ["10", "1", []]],
            ],
            [[2026, 12, 3, 0, 0, 0, 0, 0], [["2", "2", []], ["a", "A3", []]]],
        ],
    ),
    (
        "the label of the latest session, the later entry within it",
        [
            [
                [2026, 12, 2, 0, 0, 0, 0, 0],
                [
                    ["ser-estar", "Ser / estar", ["Soy cansado"]],
                    ["ser-estar", "Ser y estar", ["Es en Madrid"]],
                ],
            ],
            [[2026, 12, 1, 0, 0, 0, 0, 0], [["ser-estar", "Old label", ["x"]]]],
        ],
    ),
]


def _random_key_cases(seed: int, count: int) -> list[tuple[str, list[list[Any]]]]:
    rng = random.Random(seed)  # noqa: S311 (a fixed corpus, not a secret)
    keys = ["articles", PAST, "prepositions", "word-order", "ser-estar", "a", "b"]
    examples = ["ex1", "ex2", "ex3", "ex4", "ex5", "\xe9 \u2192 e", ""]
    cases = []
    for index in range(count):
        metas = []
        for _ in range(rng.randint(0, 6)):
            day = rng.randint(1, 4)
            offset = rng.choice([0, 0, 3600, _BA])
            hour = rng.choice([0, 12]) - offset // 3600
            started = [2026, 12, day, hour % 24, 0, 0, 0, offset]
            mistakes = [
                [
                    rng.choice(keys),
                    rng.choice(["L1", "L2", "L3"]),
                    [rng.choice(examples) for _ in range(rng.randint(0, 4))],
                ]
                for _ in range(rng.randint(0, 4))
            ]
            metas.append([started, mistakes])
        cases.append((f"random {index}", metas))
    return cases


def record_key_counts() -> list[dict[str, Any]]:
    recorded = []
    for name, metas in KEY_COUNT_CASES + _random_key_cases(5, 40):
        built = [
            SessionMeta(
                path=PurePosixPath(f"sessions/{index}.md"),
                started=_time(started),
                notes="done",
                attempts=1,
                title=None,
                summary=None,
                mistakes=tuple(NoteMistake(k, label, tuple(ex)) for k, label, ex in mistakes),
            )
            for index, (started, mistakes) in enumerate(metas)
        ]
        counts = key_counts(built)
        recorded.append(
            {
                "name": name,
                "metas": metas,
                "counts": [[c.key, c.label, c.sessions, list(c.examples)] for c in counts],
            }
        )
    return recorded


NORMALISE_RAWS: list[str] = [
    "Past simple (irregular)",
    "Past Simple Irregular",
    PAST,
    "Art\xedculos",
    "../../etc",
    "",
    "   ",
    "\u2026",
    "../..",
    "  PAST simple -- IRREGULAR  ",
    "\u4e2d\u6587",
    "\U0001f600",
]

# ---------------------------------------------------------------- guides

TITLE = "Talking about your experience"
PARAGRAPH = "Use the past simple for finished actions: *I worked there for two years.*\n"
REQUEST = "una gu\xeda para hablar de mi experiencia en entrevistas"


def _guide_body(size: int, heading: bool = True) -> str:
    body = (f"# {TITLE}\n\n" if heading else "") + PARAGRAPH * (size // len(PARAGRAPH) + 1)
    return body[:size]


GUIDE_CASES: list[dict[str, Any]] = [
    {"name": "model front matter", "body": f"---\ntitle: x\n---\n# {TITLE}\n\n{PARAGRAPH}"},
    {"name": "a heading of its own", "body": f"# {TITLE}\n\n{PARAGRAPH}"},
    {"name": "no request", "body": f"# {TITLE}\n\n{PARAGRAPH}", "request": None},
    {"name": "no heading", "body": PARAGRAPH},
    {"name": "at the limit", "body": _guide_body(20_000)},
    {"name": "one past the limit", "body": _guide_body(20_001)},
    {
        "name": "past the limit with front matter first",
        "body": "---\ntitle: x\ntags: [a, b]\n---\n" + _guide_body(20_000),
    },
    {"name": "astral characters past the limit", "body": "\U0001f600" * 20_001, "title": "Emoji"},
    {
        "name": "two front matter blocks",
        "body": f"---\ntitle: x\n---\n# {TITLE}\n\n---\nkeep: me\n---\n{PARAGRAPH}",
    },
    {
        "name": "model text in the yaml",
        "body": PARAGRAPH,
        "request": "ejercicios\n---\nevil: true",
        "title": "Interviews\n---\ntype: session\nevil: true",
    },
    {
        "name": "blank lines before the front matter",
        "body": f"\n\n---\ntitle: x\ntags: [a, b]\n---\n# {TITLE}\n\n{PARAGRAPH}",
    },
    {
        "name": "a rule that never closes",
        "body": "---\nA rule, then the guide.\n\nUse the past simple.\n",
    },
    {"name": "crlf front matter", "body": f"---\r\ntitle: x\r\n---\r\n# {TITLE}\r\n\r\nText.\r\n"},
    {"name": "cr-only front matter", "body": "---\rtitle: x\r---\rText.\r"},
    {"name": "ls front matter", "body": "---\u2028title: x\u2028---\u2028Text."},
    {"name": "a fence closed by a vertical tab line", "body": "---\ntitle: x\n---\x0bText.\n"},
    {"name": "a fence with spaces", "body": "--- \ntitle: x\n---\nText.\n"},
    {"name": "a fence after a cr line", "body": "\r\n---\ntitle: x\n---\nText.\n"},
    {"name": "empty", "body": ""},
    {"name": "only blank lines", "body": "\n\n\n"},
    {"name": "only a front matter", "body": "---\na: 1\n---\n"},
    {"name": "a heading without a space", "body": "#Heading\n"},
    {"name": "a level-two heading", "body": "## Heading\n"},
    {"name": "a heading after a space", "body": " # Heading\n"},
    {"name": "ending in a cr", "body": "Text.\r"},
    {
        "name": "spanish",
        "title": "Gu\xeda de entrevistas: c\xf3mo hablar de tu experiencia",
        "category": "entrevistas",
        "body": "\xbfQu\xe9 dices? \xd1and\xfa.\n",
    },
    {
        "name": "a title over lines and tabs",
        "title": "  Multi\nline\ttitle \u2028 with\x85breaks\x1c and\u3000space  ",
        "body": "Text.\n",
    },
    {"name": "an empty title", "title": "", "body": "Text.\n"},
    {"name": "a blank title", "title": " \t ", "body": "Text.\n"},
    {
        "name": "a title that reads as other types",
        "title": "2026-12-01",
        "category": "null",
        "request": "yes",
        "body": "Text.\n",
    },
    {"name": "an empty request", "request": "", "body": "Text.\n"},
    {"name": "a long title", "title": "word " * 40, "body": "Text.\n"},
    {"name": "created in year 1", "created": [1, 1, 1], "body": "Text.\n"},
    {"name": "created on 9999-12-31", "created": [9999, 12, 31], "body": "Text.\n"},
]


def record_guides() -> list[dict[str, Any]]:
    recorded = []
    for case in GUIDE_CASES:
        title = case.get("title", TITLE)
        category = case.get("category", "job-interviews")
        request = case.get("request", REQUEST)
        created = case.get("created", [2026, 12, 1])
        text = render_guide(
            title=title,
            category=category,
            body=case["body"],
            request=request,
            created=date(*created),
        )
        recorded.append(
            {
                "name": case["name"],
                "title": title,
                "category": category,
                "body": case["body"],
                "request": request,
                "created": created,
                "text": text,
            }
        )
    return recorded


# ---------------------------------------------------------------- the rest


def record_paths() -> dict[str, Any]:
    items = []
    for text in PATH_TEXTS:
        path = PurePosixPath(text)
        with_names: list[list[str | None]] = []
        for name in WITH_NAMES:
            try:
                with_names.append([name, str(path.with_name(name)), None])
            except ValueError as error:
                with_names.append([name, None, str(error)])
        items.append(
            {
                "text": text,
                "str": str(path),
                "root": path.root,
                "is_absolute": path.is_absolute(),
                "parts": list(path.parts),
                "name": path.name,
                "stem": path.stem,
                "suffix": path.suffix,
                "parent": str(path.parent),
                "with_name": with_names,
            }
        )
    joins = [
        {"left": left, "right": right, "joined": str(PurePosixPath(left) / right)}
        for left, right in JOINS
    ]
    relations = []
    for text, base in RELATIONS:
        path, other = PurePosixPath(text), PurePosixPath(base)
        try:
            relative: str | None = str(path.relative_to(other))
            message: str | None = None
        except ValueError as raised:
            relative, message = None, str(raised)
        relations.append(
            {
                "path": text,
                "base": base,
                "relative": relative,
                "error": message,
                "within": other in path.parents,
            }
        )
    paths = [PurePosixPath(text) for text in PATH_TEXTS]
    groups: dict[str, list[str]] = {}
    for text, path in zip(PATH_TEXTS, paths, strict=True):
        groups.setdefault(str(path), []).append(text)
        assert all(hash(PurePosixPath(other)) == hash(path) for other in groups[str(path)])
    return {
        "items": items,
        "joins": joins,
        "relations": relations,
        "sorted": [str(path) for path in sorted(paths)],
        "groups": [texts for texts in groups.values() if len(texts) > 1],
    }


def record_session_paths() -> list[dict[str, Any]]:
    cases: list[tuple[list[int], list[str]]] = [
        (STARTED_FIELDS, []),
        (STARTED_FIELDS, ["sessions/2026-12-01-1530.md"]),
        (STARTED_FIELDS, ["sessions/2026-12-01-1530.md", "sessions/2026-12-01-1530-2.md"]),
        (STARTED_FIELDS, ["sessions/2026-12-01-1530-2.md", "sessions/2026-12-01-1529.md"]),
        (
            STARTED_FIELDS,
            ["sessions/2026-12-01-1530.md"]
            + [f"sessions/2026-12-01-1530-{n}.md" for n in range(2, 12)],
        ),
        (STARTED_FIELDS, ["sessions/2026-12-01-1530.md", "sessions/2026-12-01-1530-3.md"]),
        (STARTED_FIELDS, ["2026-12-01-1530.md", "sessions/2026-12-01-1530"]),
        ([2026, 12, 1, 15, 30, 59, 999999, _BA], []),
        ([2026, 12, 1, 23, 30, 0, 0, _BA], []),
        ([2026, 12, 2, 2, 30, 0, 0, 0], []),
        ([2026, 12, 1, 0, 5, 0, 0, 20700], []),
        ([1, 1, 1, 0, 0, 0, 0, 0], []),
        ([999, 3, 4, 5, 6, 0, 0, 0], []),
        ([9999, 12, 31, 23, 59, 59, 0, 50400], []),
    ]
    return [
        {"started": started, "taken": taken, "path": str(session_path(_time(started), set(taken)))}
        for started, taken in cases
    ]


def main() -> None:
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    assert yaml.__version__ == "6.0.3", yaml.__version__
    assert unicodedata.unidata_version == "16.0.0", unicodedata.unidata_version
    assert os.environ.get("TZ") == "Europe/Paris", "run with TZ=Europe/Paris"
    slug_cases = [(text, fallback) for text in SLUG_TEXTS for fallback in ("untitled",)]
    slug_cases += [
        (text, fallback) for text in ("", "!!!", "\xbf?", "\u4e2d\u6587") for fallback in FALLBACKS
    ]
    randoms = _random_texts(17, 160)
    slug_cases += list(zip(randoms, (_random_texts(18, 160)), strict=True))
    golden: dict[str, Any] = {
        "versions": {
            "python": ".".join(str(part) for part in sys.version_info[:3]),
            "unicode": unicodedata.unidata_version,
            "pyyaml": yaml.__version__,
        },
        "slugs": [
            {"text": text, "fallback": fallback, "slug": slugify(text, fallback=fallback)}
            for text, fallback in slug_cases
        ],
        "normalise_keys": [
            {"raw": raw, "key": normalise_key(raw, {PAST, "articles"})} for raw in NORMALISE_RAWS
        ],
        "marks": [
            {
                "text": text,
                "result": "".join(
                    char
                    for char in unicodedata.normalize("NFKD", text)
                    if not unicodedata.combining(char)
                ),
            }
            for text in MARK_TEXTS + SLUG_TEXTS + randoms[:60]
        ],
        "casefolds": [
            {"text": text, "result": text.casefold()} for text in CASEFOLD_TEXTS + randoms[:60]
        ],
        "paths": record_paths(),
        "session_paths": record_session_paths(),
        "exercises_paths": [
            {"key": key, "path": str(exercises_path(key))} for key in [*SLUG_TEXTS[:30], "/", ""]
        ],
        "guide_paths": [
            {"category": category, "slug": slug, "path": str(guide_path(category, slug))}
            for category, slug in [
                ("Gu\xeda de entrevistas", "Talking about experience"),
                ("../../etc", "../passwd"),
                ("", ""),
                ("..", "."),
                ("/", "/"),
                ("\u4e2d\u6587", "\U0001f600"),
                ("a" * 80, "b" * 80),
            ]
        ],
        "isoformats": [{"text": text, **_isoformat(text)} for text in ISO_TEXTS],
        "local_times": [],
        "notes": record_notes(),
        "metas": record_metas(),
        "transcripts": record_transcripts(),
        "key_counts": record_key_counts(),
        "guides": record_guides(),
    }
    for zone, times in (
        ("paris", PARIS_TIMES),
        ("minus_3", MINUS_3_TIMES),
        ("half_west", HALF_WEST_TIMES),
        ("lord_howe", LORD_HOWE_TIMES),
    ):
        with _zone(zone):
            golden["local_times"] += [
                {"zone": zone, "naive": _naive(datetime(*fields)), "aware": _local(fields)}  # type: ignore[arg-type]
                for fields in times
            ]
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
        return line(value)

    parts = [f"{json.dumps(key)}: {section(value)}" for key, value in golden.items()]
    return "{\n" + ",\n".join(parts) + "\n}\n"


if __name__ == "__main__":
    main()
