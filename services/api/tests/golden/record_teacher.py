"""Record `teacher.json`: the tutor's prompts, the parsing of its corrections and the cutting of its
replies into sentences, in the Python api (`vt_api.teacher.{prompts,conversation,corrections}` and
`vt_api.realtime.sentences`), for `services/api/tests/teacher.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_teacher.py

The sections:
- `unicode_version`: the version of Python's Unicode database (`unicodedata.unidata_version`).
- `pystr`: Python's character classes over every code point but the surrogates. `alnum_ranges`
  holds the inclusive ranges where `str.isalnum()` is true, `space` every code point where
  `str.isspace()` is. The recorder checks the plan's rules first: `isalnum` is exactly the
  categories L*, Nd, Nl and No, `re`'s `\\w` is `isalnum` or `_`, and `re`'s `\\s` is `isspace`.
  `split_strip`: texts with what `str.split()` and `str.strip()` make of them.
- `constants`: the templates' texts (`Template.template`), `NATURALNESS`, `ADVANCED_LEVELS` and
  the splitter's `_ABBREVIATIONS`, sorted.
- `substitute`: templates, the values given, and what `Template.substitute` returns. Only
  templates it accepts: a bare `$` or a missing name raises in Python, and the Rust function has
  no error to return.
- `substitute_refused`: templates `Template.substitute` refuses, the class of what it raised, and
  `safe`: what `Template.safe_substitute` returns, which is the Rust ruling (a placeholder with no
  value, and a `$` that starts none, stay as written). The prompts hold none.
- `explanation_language`: every level and explanation choice with several native languages.
- `histories` and `reply_messages`: the full message list of `reply_messages` for every level, every
  explanation choice, every topic of `TOPICS` (none, empty, plain, and holding `$`, `$$`,
  `${x}`), with and without memory, and a short and a long history. `EXTRA_TOPICS` and
  `EXTRA_MEMORIES` (placeholders of the template itself, `$0` and backslashes, white space) go
  through two profiles only, each with a memory and a history picked to keep the file small, and
  so does an empty history.
- `correction_messages`: the full message list for every level and explanation choice, with a
  plain message in Spanish and a message holding `$` with a native language holding `$`.
- `parse_correction`: raw answers with the message they correct, and either the result
  (`corrected` and the items as `model_dump` writes them) or the message of the
  `CorrectionParseError` raised.
- `lone_surrogates`: the same for answers whose JSON escapes leave a lone surrogate in a string.
  Python keeps the surrogate; the result here holds U+FFFD in its place, which is milestone 1's
  ruling (`vt_contracts::python::text_of`): a Rust `String` cannot hold a surrogate.
- `nesting` and `long_integers`: answers built as `prefix + generated + suffix`, where the generated
  part is `size` nested lists (`[` * size + `]` * size) or an integer of `size` nines. Either the
  result, or `python_raises`: the class of the exception Python lets out of `parse_correction`,
  which is not a `CorrectionParseError`. The sizes stay clear of the band where Python 3.14's
  nesting limit depends on the stack left (depth 10000 parses here, 100000 does not).
- `normalise`: every string in the `parse_correction` corpus (the messages, and every string value
  of the answers that decode) and `NORMALISE_EXTRAS`, with `normalise` of each.
- `splitter`: every text of `SPLITTER_TEXTS` and of the abbreviations fed whole, and in chunks of
  1, 2, 3 and 7 code points (`chunk` is `null` for whole). `feeds` counts the calls to `feed`;
  `emitted` lists `[feed index, sentence]` in order; `flush` is what `flush` returned after.
- `speakable`: every sentence the splitter returned, and `SPEAKABLE_EXTRAS`, with `speakable` of
  each (`null` for `None`).
- `long_replies`: `LONG_REPLIES`, about 4000 characters each, fed one character at a time, as
  `splitter` writes them: a reply as a model streams it, CJK text that never ends a sentence, one
  sentence holding an abbreviation every few words (each `feed` rescans and splits all of it, so
  Python takes seconds), and words without an end.
"""

import contextlib
import json
import re
import string
import sys
import time
import unicodedata
from pathlib import Path
from typing import Any

from vt_api.domain.llm import ChatMessage
from vt_api.realtime import sentences
from vt_api.realtime.sentences import SentenceSplitter, speakable
from vt_api.teacher import prompts
from vt_api.teacher.conversation import (
    ADVANCED_LEVELS,
    correction_messages,
    explanation_language,
    reply_messages,
)
from vt_api.teacher.corrections import CorrectionParseError, normalise, parse_correction
from vt_contracts.learner import LearnerProfile

OUTPUT = Path(__file__).with_name("teacher.json")

LEVELS = ["A1", "A2", "B1", "B2", "C1", "C2"]
EXPLANATIONS = ["english", "native"]
ORIGINAL = "yesterday I have went to the beach"
CHUNKS: list[int | None] = [None, 1, 2, 3, 7]

ALNUM_CATEGORIES = frozenset({"Lu", "Ll", "Lt", "Lm", "Lo", "Nd", "Nl", "No"})

# ---------------------------------------------------------------- pystr

SPLIT_STRIP_TEXTS: list[str] = [
    "",
    "   ",
    "a b",
    "  a  b  ",
    "\x1c a \x1f",
    "a\x1cb\x1dc\x1ed\x1ff",
    "\x1c\x1d\x1e\x1f",
    "\N{NEXT LINE}x\N{NEXT LINE}",
    "\N{NO-BREAK SPACE}x\N{IDEOGRAPHIC SPACE}",
    "a\N{ZERO WIDTH SPACE}b",  # not white space
    "\N{ZERO WIDTH NO-BREAK SPACE}x",  # not white space
    "a\N{MONGOLIAN VOWEL SEPARATOR}b",  # not white space since Unicode 6.3
    "a\N{LINE SEPARATOR}b\N{PARAGRAPH SEPARATOR}c",
    "\t\n\x0b\x0c\r",
    "a\N{NARROW NO-BREAK SPACE}b\N{MEDIUM MATHEMATICAL SPACE}c",
    "\N{OGHAM SPACE MARK}x\N{EN QUAD}y\N{HAIR SPACE}",
    "a\x00b",
    "a\x1bb",  # escape: not white space
    " Mr.\x1fSmith ",
]

# ---------------------------------------------------------------- prompts

# (template, values). All accepted by `Template.substitute`.
SUBSTITUTE_CASES: list[tuple[str, list[tuple[str, str]]]] = [
    ("$level", [("level", "B1")]),
    ("${level}", [("level", "B1")]),
    ("$$", []),
    ("$$level", [("level", "B1")]),
    ("$$$level", [("level", "B1")]),
    ("$$$$", []),
    ("price: $$5", []),
    ("$a$b", [("a", "1"), ("b", "2")]),
    ("${a}b", [("a", "1")]),
    ("${a}${b}", [("a", "1"), ("b", "2")]),
    ("$ab", [("ab", "x"), ("a", "y")]),  # the longest name
    ("$a_1.", [("a_1", "x")]),
    ("$a-$b", [("a", "A"), ("b", "B")]),
    ("$_", [("_", "u")]),
    ("$_x9", [("_x9", "v")]),
    ("$Level and $LEVEL", [("Level", "L"), ("LEVEL", "U")]),  # case-sensitive names
    ("$caf\N{LATIN SMALL LETTER E WITH ACUTE}", [("caf", "X")]),  # names are ASCII
    ("${x} and $x", [("x", "$y")]),  # a value's `$` stays
    ("$x", [("x", "${x}$$\\1$0 \\g<0> $")]),
    ("$x$x", [("x", "1")]),
    ("$x\n$y", [("x", "1"), ("y", "2")]),
    ("$a", [("a", "1"), ("b", "2")]),  # an unused value
    ("$a", [("a", "")]),
    ("no placeholders", []),
    ("", []),
    ("{braces} stay $x", [("x", "{0}")]),
    ("$$x $${x}", [("x", "never")]),
    (prompts.TOPIC.template, [("topic", "$topic")]),
    (prompts.TOPIC.template, [("topic", "travel")]),
    (prompts.CONVERSATION.template, [("level", "B1"), ("topic", ""), ("memory", "")]),
    (prompts.CONVERSATION.template, [("level", "$memory"), ("topic", "$level"), ("memory", "$$")]),
    (
        prompts.CORRECTIONS.template,
        [("level", "C1"), ("naturalness", prompts.NATURALNESS), ("language", "English")],
    ),
    ("$x}", [("x", "X")]),
    ("${x}}", [("x", "X")]),
    ("$x.$y", [("x", "X"), ("y", "Y")]),
    ("${x}${x}$x", [("x", "X")]),
]

# (template, values) that `Template.substitute` refuses: a missing name (`KeyError`) or a `$` that
# starts no placeholder (`ValueError`).
SUBSTITUTE_REFUSED: list[tuple[str, list[tuple[str, str]]]] = [
    ("$x", []),
    ("${x}", []),
    ("${X}", [("x", "lower")]),
    ("$level_x", [("level", "B1")]),
    ("$x and $y", [("x", "X")]),
    ("${x", [("x", "X")]),
    ("${", []),
    ("${}", []),
    ("$", []),
    ("a $ b", []),
    ("$x$", [("x", "X")]),
    ("$1", [("1", "one")]),
    ("${1}", [("1", "one")]),
    ("$-", []),
    ("${ x }", [("x", "X")]),
    ("$\N{LATIN SMALL LETTER E WITH ACUTE}", [("\N{LATIN SMALL LETTER E WITH ACUTE}", "e")]),
    ("$\N{KELVIN SIGN}", [("\N{KELVIN SIGN}", "K")]),  # not ASCII, whatever its case
    ("$\N{LATIN SMALL LETTER LONG S}", [("\N{LATIN SMALL LETTER LONG S}", "s")]),
    ("$$${", []),
    ("${x$y}", [("y", "Y")]),
    ("${x}$", [("x", "X")]),
    ("cost: $5 and $$5", []),
]

NATIVES = ["es", "pt-BR", "", "$x ${level}", "zh-Hant"]

# ---------------------------------------------------------------- conversation

TOPICS: list[str | None] = [None, "", "travel", "prices in $", "$$", "${x}"]
EXTRA_TOPICS: list[str] = [
    "$level and ${memory} and $topic",
    "$1 \\1 \\g<0> $0",
    " ",  # truthy: a topic
    "  job interview  ",  # never stripped
    "caf\N{LATIN SMALL LETTER E WITH ACUTE} \N{HOT BEVERAGE}\nnext line\x1c",
]
MEMORY = (
    "What you know about this learner from their learning folder:\n"
    "- Goals: Save $100 for ${trip}\n"
    "- Recurring mistakes: $$ and $level (4 sessions) {0}"
)
MEMORIES = ["", MEMORY]
EXTRA_MEMORIES = [" ", "\n", "$memory"]

HISTORIES: dict[str, list[ChatMessage]] = {
    "empty": [],
    "short": [ChatMessage("user", "Hi!")],
    "long": [
        ChatMessage("user", "Hi!"),
        ChatMessage("assistant", "Hello! How was your day?"),
        ChatMessage("user", "Good, I goed to the park. It cost $5."),
        ChatMessage("assistant", "That sounds fun! ${x} $$"),
        ChatMessage("user", "caf\N{LATIN SMALL LETTER E WITH ACUTE}  \x1c "),
        ChatMessage("assistant", ""),
        ChatMessage("user", "Bye \N{WAVING HAND SIGN}"),
    ],
}

# ---------------------------------------------------------------- corrections


def _item(**overrides: Any) -> dict[str, Any]:
    item: dict[str, Any] = {
        "original": "have went",
        "suggestion": "went",
        "kind": "grammar",
        "explanation": "Pasado simple.",
    }
    return item | overrides


def _without(key: str) -> dict[str, Any]:
    item = _item()
    del item[key]
    return item


def _answer(corrected: Any, *items: dict[str, Any]) -> str:
    return json.dumps({"corrected": corrected, "items": list(items)})


GOOD = _answer("Yesterday I went to the beach", _item())
CORRECTED = "Yesterday I went to the beach"

ACUTE_E = "\N{LATIN SMALL LETTER E WITH ACUTE}"
CAFE_COMPOSED = "caf" + ACUTE_E
CAFE_DECOMPOSED = "cafe\N{COMBINING ACUTE ACCENT}"
KA_VISARGA = "\N{DEVANAGARI LETTER KA}\N{DEVANAGARI SIGN VISARGA}"
WENT_ZH = "\U00006211\U000053bb\U00004e86"  # wo qu le: "I went"
ODOS_UPPER = (
    "\N{GREEK CAPITAL LETTER OMICRON}\N{GREEK CAPITAL LETTER DELTA}"
    "\N{GREEK CAPITAL LETTER OMICRON}\N{GREEK CAPITAL LETTER SIGMA}"
)
ODOS_MEDIAL = (
    "\N{GREEK SMALL LETTER OMICRON}\N{GREEK SMALL LETTER DELTA}"
    "\N{GREEK SMALL LETTER OMICRON}\N{GREEK SMALL LETTER SIGMA}"
)
ISTANBUL = "\N{LATIN CAPITAL LETTER I WITH DOT ABOVE}stanbul"

# (original, suggestion): an item that `normalise` may make a no-op, next to a real one.
NO_OP_PAIRS: list[tuple[str, str]] = [
    ("went", "went"),
    ("Beach.", "beach"),
    ("  went ", "WENT!"),
    ("I'm", "Im"),  # the apostrophe is a word character here
    ("don\N{RIGHT SINGLE QUOTATION MARK}t", "don't"),
    (CAFE_COMPOSED, CAFE_DECOMPOSED),
    (CAFE_DECOMPOSED, "cafe"),
    ("a\N{UNDERTIE}b", "a b"),
    ("x\N{SUPERSCRIPT TWO}", "x2"),
    ("x\N{SUPERSCRIPT TWO}", "x \N{SUPERSCRIPT TWO}"),
    (KA_VISARGA, "\N{DEVANAGARI LETTER KA}"),
    ("great \N{GRINNING FACE}", "great"),
    ("\N{ARABIC-INDIC DIGIT THREE}", "3"),
    ("a_b", "a b"),
    ("a\x1cb", "a b"),
    ("a\x1fb\N{NEXT LINE}", "a  b"),
    (WENT_ZH + "\N{IDEOGRAPHIC FULL STOP}", WENT_ZH),
    (ODOS_UPPER, ODOS_MEDIAL),  # lower() gives a final sigma
    (ISTANBUL, "i stanbul"),  # lower() gives i and a combining dot, which is not a word character
    (ISTANBUL, "istanbul"),
    ("\N{CIRCLED LATIN CAPITAL LETTER A}", ""),
    ("\N{ROMAN NUMERAL TWELVE}", "\N{SMALL ROMAN NUMERAL TWELVE}"),
    ("", ""),
]

RAW_CASES: list[tuple[str, str]] = [
    # The Python tests'.
    (GOOD, ORIGINAL),
    ("Sure! Here you go:\n```json\n" + _answer("Yesterday I went", _item()) + "\n```", ORIGINAL),
    (
        _answer(CORRECTED, _item(kind="tense"), _item(original="Beach.", suggestion="beach")),
        ORIGINAL,
    ),
    (_answer("Yesterday, I have went to the beach."), ORIGINAL),
    (_answer(CORRECTED), ORIGINAL),
    (_answer(ORIGINAL, _item()), ORIGINAL),
    ("no json here", ORIGINAL),
    ("{not: json}", ORIGINAL),
    ('{"items": []}', ORIGINAL),
    ("} backwards {", ORIGINAL),
    # Fences and chatter.
    ("```\n" + GOOD + "\n```", ORIGINAL),
    ("```json\n" + GOOD + "\n```\n\nI fixed one mistake.", ORIGINAL),
    ("Here: " + GOOD + " Hope this helps :}", ORIGINAL),  # the last brace is the chatter's
    ("Use {this} shape: " + GOOD, ORIGINAL),  # the first brace is the chatter's
    ('The model said "{" then ' + GOOD, ORIGINAL),
    (GOOD + " " + GOOD, ORIGINAL),
    ("\N{ZERO WIDTH NO-BREAK SPACE}" + GOOD + "\N{ZERO WIDTH NO-BREAK SPACE}", ORIGINAL),
    ("", ORIGINAL),
    ("{", ORIGINAL),
    ("}{", ORIGINAL),
    ("{}", ORIGINAL),
    # Nested braces.
    (
        _answer(
            "Yesterday I went {to} the beach",
            _item(explanation="Use {past} simple, not {present} perfect: {}."),
        ),
        ORIGINAL,
    ),
    (
        '{"corrected": "Yesterday I went", "meta": {"a": {"b": [1, {"c": null}]}}, "items": ['
        + json.dumps(_item())
        + "]}",
        ORIGINAL,
    ),
    # Kinds.
    (
        _answer(
            CORRECTED,
            _item(original="a1", kind="tense"),
            _item(original="a2", kind="Grammar"),
            _item(original="a3", kind=" grammar "),
            _item(original="a4", kind=""),
            _item(original="a5", kind="vocabulary"),
            _item(original="a6", kind="spelling"),
            _item(original="a7", kind="naturalness"),
            _item(original="a8", kind="punctuation"),
            _item(original="a9", kind="grammar"),
        ),
        ORIGINAL,
    ),
    # Missing fields.
    (_answer(CORRECTED, _without("kind")), ORIGINAL),
    (_answer(CORRECTED, _without("explanation")), ORIGINAL),
    (_answer(CORRECTED, {"original": "have went", "suggestion": "went"}), ORIGINAL),
    (_answer(CORRECTED, _without("original")), ORIGINAL),
    (_answer(CORRECTED, _without("suggestion")), ORIGINAL),
    (json.dumps({"corrected": CORRECTED}), ORIGINAL),
    (json.dumps({"items": [_item()]}), ORIGINAL),
    (_answer(CORRECTED, {}), ORIGINAL),
    # Not strings, where pydantic's lax `str` takes only strings.
    (_answer(5, _item()), ORIGINAL),
    (_answer(None, _item()), ORIGINAL),
    (_answer(True, _item()), ORIGINAL),
    (_answer(["x"], _item()), ORIGINAL),
    (_answer({"a": 1}, _item()), ORIGINAL),
    (_answer(1.5, _item()), ORIGINAL),
    ('{"corrected": NaN, "items": []}', ORIGINAL),
    ('{"corrected": Infinity, "items": []}', ORIGINAL),
    ('{"corrected": -Infinity, "items": []}', ORIGINAL),
    ('{"corrected": 1e400, "items": []}', ORIGINAL),
    ('{"corrected": 12345678901234567890, "items": []}', ORIGINAL),
    (_answer(CORRECTED, _item(original=1)), ORIGINAL),
    (_answer(CORRECTED, _item(suggestion=None)), ORIGINAL),
    (_answer(CORRECTED, _item(kind=None)), ORIGINAL),
    (_answer(CORRECTED, _item(kind=1)), ORIGINAL),
    (_answer(CORRECTED, _item(explanation=None)), ORIGINAL),
    (_answer(CORRECTED, _item(explanation=0)), ORIGINAL),
    (_answer(CORRECTED, _item(explanation=["a"])), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": None}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": {}}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": _item()}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": "x"}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": [1]}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": [None]}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": [[_item()]]}), ORIGINAL),
    (json.dumps({"corrected": CORRECTED, "items": ["have went"]}), ORIGINAL),
    # Extra fields are ignored, whatever they hold.
    (
        '{"corrected": "Yesterday I went", "score": NaN, "items": ['
        '{"original": "have went", "suggestion": "went", "confidence": Infinity, '
        '"severity": -Infinity, "kind": "spelling", "tags": [null, true]}]}',
        ORIGINAL,
    ),
    ('{"corrected": "Yesterday I went", "n": -0, "m": 1.0e5, "o": 1E-5, "items": []}', ORIGINAL),
    # No-op items, and nothing to fix.
    (_answer("YESTERDAY I HAVE WENT TO THE BEACH!!!", _item()), ORIGINAL),
    (_answer("yesterday i have went to the beach \N{GRINNING FACE}", _item()), ORIGINAL),
    (_answer("  yesterday I have   went\tto the beach  ", _item()), ORIGINAL),
    (
        _answer(
            CORRECTED,
            _item(original="went", suggestion="WENT"),
            _item(original="a", suggestion="A."),
        ),
        ORIGINAL,
    ),
    (_answer(CORRECTED, _item(), _item(), _item()), ORIGINAL),  # duplicates are kept
    (
        _answer(
            CORRECTED,
            _item(original="the beach", suggestion="the sea", kind="vocabulary"),
            _item(),
            _item(original="yesterday", suggestion="Yesterday"),
        ),
        ORIGINAL,
    ),
    # White space around the fields: Python's strip().
    (
        _answer(
            "\x1c  Yesterday I went \x1f\n",
            _item(
                original="\N{NEXT LINE}have went\N{IDEOGRAPHIC SPACE}",
                suggestion="\x1dwent\x1e",
                explanation="\N{NO-BREAK SPACE}Pasado simple.\t",
            ),
        ),
        ORIGINAL,
    ),
    (
        _answer(
            "\N{ZERO WIDTH SPACE}Yesterday I went\N{ZERO WIDTH SPACE}",
            _item(
                original="\N{ZERO WIDTH SPACE}have went",
                suggestion="went\N{ZERO WIDTH NO-BREAK SPACE}",
            ),
        ),
        ORIGINAL,
    ),
    (_answer("", _item()), ORIGINAL),  # the corrected text may be empty
    (_answer("   ", _item()), ORIGINAL),
    (_answer("", _item()), ""),
    (_answer(""), ""),
    (_answer("x", _item()), "?!"),
    (_answer("?!", _item()), "..."),
    # Broken JSON.
    ('{"corrected": "a", }', ORIGINAL),
    ("{'corrected': 'a', 'items': []}", ORIGINAL),
    ('{"corrected": "a" "items": []}', ORIGINAL),
    ('{"corrected": "a", // a comment\n "items": []}', ORIGINAL),
    ('{"corrected": "Yesterday\nI went", "items": []}', ORIGINAL),  # a raw line break in a string
    ('{"corrected": "Yesterday\tI went", "items": []}', ORIGINAL),
    ('{"corrected": "Yesterday I went", "items": [{"original": "have went"}', ORIGINAL),
    ('{"corrected": "Yesterday I went", "items": [', ORIGINAL),
    ('{"corrected": nan, "items": []}', ORIGINAL),
    ('{"corrected": "a", "n": 01, "items": []}', ORIGINAL),
    ('{"corrected": "a", "n": .5, "items": []}', ORIGINAL),
    ('{"corrected": "a", "n": +1, "items": []}', ORIGINAL),
    ('{"corrected": "a", "items": [],}', ORIGINAL),
    ('{\x1c"corrected": "a", "items": []}', ORIGINAL),  # not JSON's white space
    ('{"corrected":\N{NO-BREAK SPACE}"a", "items": []}', ORIGINAL),
    ('{"corrected": "a\\x41", "items": []}', ORIGINAL),
    ('{"corrected": "a\\u12", "items": []}', ORIGINAL),
    ('{"corrected": "a\\', ORIGINAL),
    ('{"corrected": "Yesterday I went", "items": []} trailing } brace', ORIGINAL),
    # Escapes and duplicate keys.
    (
        '{"corrected": "Yesterday I went to the caf\\u00e9 \\ud83d\\ude00 \\/ \\t", "items": ['
        '{"original": "have went", "suggestion": "w\\u0065nt", "explanation": "\\u00C9\\"\\\\"}]}',
        ORIGINAL,
    ),
    (
        '{"corrected": "\\u001cYesterday I went\\u001f", "items": [{"original": "have\\u0000went", '
        '"suggestion": "\\u001dwent\\u001e"}]}',
        ORIGINAL,
    ),
    (
        '{"corrected": 1, "corrected": "Yesterday I went", "items": [' + json.dumps(_item()) + "]}",
        ORIGINAL,
    ),
    (
        '{"corrected": "Yesterday I went", "items": [' + json.dumps(_item()) + '], "items": []}',
        ORIGINAL,
    ),
    # Unicode, unescaped.
    (
        _answer(
            "Ayer fui a la playa \N{GRINNING FACE} \U000065e5\U0000672c",
            _item(original=CAFE_DECOMPOSED, suggestion=CAFE_COMPOSED, kind="spelling"),
            _item(original=KA_VISARGA, suggestion="\N{DEVANAGARI LETTER KA}"),
            _item(original="\N{ARABIC-INDIC DIGIT ONE}\N{ARABIC-INDIC DIGIT TWO}", suggestion="12"),
            _item(
                original="x\N{SUPERSCRIPT TWO}", suggestion="x2", explanation="\N{SUPERSCRIPT TWO}"
            ),
            _item(original="a\N{UNDERTIE}b", suggestion="a_b"),
        ),
        "ayer fui a la playa",
    ),
]
RAW_CASES += [
    (_answer(CORRECTED, _item(), _item(original=original, suggestion=suggestion)), ORIGINAL)
    for original, suggestion in NO_OP_PAIRS
]
RAW_CASES += [
    (_answer(corrected, _item()), original)
    for corrected, original in [
        (CAFE_DECOMPOSED, "cafe"),  # nothing to fix: normalise drops the combining mark
        (CAFE_COMPOSED, "cafe"),
        (KA_VISARGA, "\N{DEVANAGARI LETTER KA}"),
        ("a\N{UNDERTIE}b", "a b"),
        ("x\N{SUPERSCRIPT TWO}", "x2"),
        ("a\x1cb", "A B"),
        (ODOS_UPPER, ODOS_MEDIAL),
        (ISTANBUL, "i stanbul"),
    ]
]
ITEM = json.dumps(_item())
RAW_CASES += [
    # Escaped keys and values read as the keys and values they spell.
    ('{"corr\\u0065cted": "Yesterday I went", "it\\u0065ms": [' + ITEM + "]}", ORIGINAL),
    (
        '{"corrected": "Yesterday I went", "items": [{"original": "have went", '
        '"suggestion": "went", "kind": "voc\\u0061bulary"}]}',
        ORIGINAL,
    ),
    ('{"corrected\\ud800": "Yesterday I went", "items": [' + ITEM + "]}", ORIGINAL),
    ('{"": 1, "corrected": "Yesterday I went", "items": [' + ITEM + "]}", ORIGINAL),
    # Kinds that only look known.
    (_answer(CORRECTED, _item(kind="Vocabulary")), ORIGINAL),
    (_answer(CORRECTED, _item(kind="vocabulary\x00")), ORIGINAL),
    (_answer(CORRECTED, _item(kind="spelling ")), ORIGINAL),
    # A correction nested where a string belongs, and items that are not a list.
    ('{"corrected": {"corrected": "Yesterday I went"}, "items": [' + ITEM + "]}", ORIGINAL),
    ('{"corrected": [["Yesterday I went"]], "items": [' + ITEM + "]}", ORIGINAL),
    ('{"corrected": "Yesterday I went", "items": {"0": ' + ITEM + "}}", ORIGINAL),
    ('{"corrected": "Yesterday I went", "items": {"items": [' + ITEM + "]}}", ORIGINAL),
    ('{"correction": {"corrected": "Yesterday I went", "items": [' + ITEM + "]}}", ORIGINAL),
    # A repeated key inside an item: the last one counts.
    (
        '{"corrected": "Yesterday I went", "items": [{"original": "went", '
        '"original": "have went", "suggestion": "went"}]}',
        ORIGINAL,
    ),
    # JSON's own white space everywhere it may go, and characters strings may hold unescaped.
    (
        '{ \t\r\n"corrected" \n: "Yesterday I went" ,\r"items" : [ ' + ITEM + " ] \t}",
        ORIGINAL,
    ),
    (
        json.dumps(
            {
                "corrected": "Yesterday\x7f I\N{NEXT LINE}went\N{LINE SEPARATOR}",
                "items": [_item(explanation="\N{PARAGRAPH SEPARATOR}x\x7f")],
            },
            ensure_ascii=False,
        ),
        ORIGINAL,
    ),
    # Numbers Python reads, in fields nobody reads.
    (
        '{"corrected": "Yesterday I went", "big": 1e999999, "tiny": -1e-999999, "items": []}',
        ORIGINAL,
    ),
    (
        '{"corrected": "Yesterday I went", "n": -' + "9" * 4300 + ', "items": [' + ITEM + "]}",
        ORIGINAL,
    ),
    (
        '{"corrected": "Yesterday I went", "n": 1.5E+3, "m": -0.0, "items": [' + ITEM + "]}",
        ORIGINAL,
    ),
    # Chatter that is JSON too, and text after the object.
    ("true " + _answer(CORRECTED, _item()), ORIGINAL),
    ('{"corrected": "a"}garbage}', ORIGINAL),
    (_answer(CORRECTED, _item()) + "\n\n{}", ORIGINAL),
]

GOED = '{"original": "goed", "suggestion": "went"}'
LONE_SURROGATE_CASES: list[tuple[str, str]] = [
    ('{"corrected": "I went \\ud800 home", "items": [' + GOED + "]}", "I goed home"),
    (
        '{"corrected": "I went home", "items": ['
        '{"original": "goed \\udfff", "suggestion": "went"}]}',
        "I goed home",
    ),
    (
        '{"corrected": "I went home", "items": ['
        '{"original": "went\\ud800", "suggestion": "went"}]}',
        "I goed home",
    ),
    ('{"corrected": "I went \\ude00\\ud83d home", "items": [' + GOED + "]}", "I goed home"),
    ('{"corrected": "I went \\ud83dx home", "items": [' + GOED + "]}", "I goed home"),
    (
        '{"corrected": "I went home", "items": [{"original": "goed", "suggestion": "went", '
        '"explanation": "\\udbff"}]}',
        "I goed home",
    ),
    ('{"corrected": "I goed home\\ud800", "items": [' + GOED + "]}", "I goed home"),
]

NESTING_PREFIX = (
    '{"corrected": "Yesterday I went to the beach", "items": ['
    + json.dumps(_item())
    + '], "deep": '
)
NESTING_SUFFIX = "}"
NESTING_SIZES = [1, 100, 900, 100_000]
INTEGER_PREFIX = '{"corrected": "Yesterday I went to the beach", "n": '
INTEGER_SUFFIX = ', "items": [' + json.dumps(_item()) + "]}"
INTEGER_SIZES = [1, 20, 4300, 4301]

NORMALISE_EXTRAS: list[str] = [
    "  I'm FINE, thanks!! ",
    CAFE_COMPOSED,
    CAFE_DECOMPOSED,
    "CAF\N{LATIN CAPITAL LETTER E WITH ACUTE}",
    KA_VISARGA,
    "a\N{UNDERTIE}b",
    "x\N{SUPERSCRIPT TWO}",
    "snake_case __x__",
    "\U000065e5\U0000672c\U00008a9e\N{IDEOGRAPHIC COMMA}"
    "\U000030c6\U000030b9\U000030c8\N{IDEOGRAPHIC FULL STOP}",
    "\N{GRINNING FACE} smile",
    "\N{ARABIC-INDIC DIGIT ONE}\N{ARABIC-INDIC DIGIT TWO}\N{ARABIC-INDIC DIGIT THREE}",
    "a\x1cb\x1dc\x1ed\x1fe",
    "a\N{NEXT LINE}b",
    ODOS_UPPER,
    "\N{GREEK CAPITAL LETTER SIGMA}",
    "\N{GREEK CAPITAL LETTER SIGMA}\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER SIGMA}.",
    ISTANBUL,
    "\N{LATIN CAPITAL LETTER D WITH SMALL LETTER Z WITH CARON}emal",
    "\N{ROMAN NUMERAL TWELVE}",
    "\N{CIRCLED LATIN CAPITAL LETTER A}",
    "don't",
    "don\N{RIGHT SINGLE QUOTATION MARK}t",
    "'quoted'",
    "''",
    "'",
    "   ",
    "",
    "MIXED Case\tTabs\nNewlines",
    "\N{NO-BREAK SPACE}nbsp\N{NO-BREAK SPACE}",
    "\N{LATIN SMALL LIGATURE FI}le",
    "\N{LATIN CAPITAL LETTER SHARP S}",
    "\N{KELVIN SIGN}",
    "\N{OHM SIGN}",
    "\N{MATHEMATICAL BOLD CAPITAL A}",
    "\N{FULLWIDTH LATIN CAPITAL LETTER A}",
    "\N{CIRCLED DIGIT ONE}",
    "\N{DOUBLE EXCLAMATION MARK}",
    "e.g. U.S.A.",
    "it's-a well-known fact",
    "\N{ZERO WIDTH SPACE}a\N{ZERO WIDTH JOINER}b",
    "\N{HANGUL SYLLABLE GA}",
    "\N{MODIFIER LETTER APOSTROPHE}n",
    "\N{GREEK CAPITAL LETTER ALPHA WITH PROSGEGRAMMENI}",
    "\N{COMBINING GREEK YPOGEGRAMMENI}",
    "\N{EMOJI MODIFIER FITZPATRICK TYPE-4}",
    "\N{HEAVY BLACK HEART}\N{VARIATION SELECTOR-16}",
    "1\N{VARIATION SELECTOR-16}\N{COMBINING ENCLOSING KEYCAP}",
    "\U0000e000",  # private use
    "\U0010ffff",  # a noncharacter
    # The final sigma: after a cased letter, past case-ignorable ones (`'`, `.`, marks).
    "\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER SIGMA}'\N{GREEK CAPITAL LETTER BETA}",
    "\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER SIGMA}'",
    "\N{GREEK CAPITAL LETTER ALPHA}.\N{GREEK CAPITAL LETTER SIGMA}",
    "\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER SIGMA}\N{COMBINING ACUTE ACCENT}",
    "\N{GREEK CAPITAL LETTER ALPHA}\N{GREEK CAPITAL LETTER SIGMA}1",
    "1\N{GREEK CAPITAL LETTER SIGMA}",
    "\N{GREEK CAPITAL LETTER SIGMA}\N{GREEK CAPITAL LETTER SIGMA}",
    "\N{GREEK CAPITAL LETTER OMEGA}\N{GREEK CAPITAL LETTER SIGMA} \N{GREEK CAPITAL LETTER SIGMA}A",
]

# ---------------------------------------------------------------- the splitter

NIHAO = "\U00004f60\U0000597d"  # ni hao
CJK_REPLY = (
    NIHAO
    + "\N{IDEOGRAPHIC FULL STOP}\U00006211\U00005f88\U0000597d\N{FULLWIDTH EXCLAMATION MARK}"
    + "\U00004f60\U00005462\N{FULLWIDTH QUESTION MARK}"
)
NIHONGO_DESU = "\U000065e5\U0000672c\U00008a9e\U00003067\U00003059"

SPLITTER_TEXTS: list[str] = [
    # The Python tests', whole.
    "Nice! What did you do? Tell me.",
    "Really?! Wow. ",
    'He said "hi." Then he left.',
    "It costs 3.5 euros. OK",
    "Ask Mr. Brown, e.g. today. Yes",
    "Well... maybe",
    "First line\n\nSecond line",
    "\nHello. ",
    "**Great!** Now you.",
    "   ",
    "",
    # Abbreviations, and words that are not.
    "The U.S. team won. Yes",
    "Ask Dr.\nWho. Then",
    "Ask Dr\nWho. Then",
    "Mr.\n\nSmith",
    "Mr.Smith arrived. Hi",
    "(Mr.) Brown left. Yes",
    "Cats vs. dogs? Cats! OK",
    "Live on Main St. near the park. Fine",
    'Use e.g. "this". Or i.e. that. Done',
    "No. 5 is here. Yes",
    "etc. and so on. OK",
    "Mr. Mrs. Ms. Dr. St. Vs. E.g. I.e. End. Next",
    "Hello Mr.\x1fSmith. Bye",
    "Hello Mr.\N{NEXT LINE}Smith. Bye",
    "Hello Mr.\N{NO-BREAK SPACE}Smith. Bye",
    "Hello Mr.\N{ZERO WIDTH SPACE} Smith. Bye",
    "MR.\N{IDEOGRAPHIC SPACE}SMITH. BYE",
    # Numbers.
    "Pi is 3.14159! Wow",
    "Version 2.0.1 is out. Yes",
    "Call 1. Then 2. Then 3.",
    "It was 1.5. Next",
    "3.\n5",
    # Ellipses and runs of end marks.
    "Well... maybe. Yes",
    "Well\N{HORIZONTAL ELLIPSIS}  maybe\N{HORIZONTAL ELLIPSIS} yes",
    "Hmm.... OK",
    "Wait . . . what?",
    "...",
    ". . .",
    "!!! ??? ...",
    "Really?! Wow!? No!!! Yes?? Fine",
    "Hm.?!\N{HORIZONTAL ELLIPSIS} Ok",
    # Quotes and brackets after the end mark.
    'What?!" he said. Then',
    "She asked 'why?' and left. Yes",
    "(Like this.) Next one",
    "[Done!] Next",
    'He said "Stop!") Then',
    "Done.)] Next",
    "Done.\"'*_ Next",
    "Done.}{ Next. Yes",
    "\N{LEFT DOUBLE QUOTATION MARK}Curly.\N{RIGHT DOUBLE QUOTATION MARK} Next one. Yes",
    "\N{LEFT SINGLE QUOTATION MARK}Single.\N{RIGHT SINGLE QUOTATION MARK} Next. Yes",
    "\N{LEFT-POINTING DOUBLE ANGLE QUOTATION MARK}Guillemets."
    "\N{RIGHT-POINTING DOUBLE ANGLE QUOTATION MARK} Next. Yes",
    # Markdown.
    "_Nice._ Next",
    "*Wow!* OK",
    "`code.` Next. Yes",
    "**Bold.**  _It._ ~~Strike.~~ Next",
    "# Title\nSome text. More",
    "- item one\n- item two\n- item three",
    "1. First\n2. Second",
    "```python\nprint('hi.')\n```\nDone.",
    "Use `x.y()` here. Then",
    "> Quoted. Line\n> two",
    "| a | b |\n|---|---|",
    # Emoji.
    "Great job! \N{CLAPPING HANDS SIGN} Keep going. \N{SLIGHTLY SMILING FACE}",
    "I love it \N{SMILING FACE WITH HEART-SHAPED EYES}! Yes",
    "\N{THUMBS UP SIGN}\N{EMOJI MODIFIER FITZPATRICK TYPE-4} Nice. "
    "\N{REGIONAL INDICATOR SYMBOL LETTER E}\N{REGIONAL INDICATOR SYMBOL LETTER S} Spain!",
    "\N{WOMAN}\N{ZERO WIDTH JOINER}\N{PERSONAL COMPUTER} codes. "
    "\N{HEAVY BLACK HEART}\N{VARIATION SELECTOR-16} Love it!",
    "Done! \N{GRINNING FACE}\N{GRINNING FACE}\N{GRINNING FACE} Next",
    "Wow!\N{GRINNING FACE} Next",
    # CJK and other scripts' punctuation: none of it ends a sentence here.
    CJK_REPLY,
    NIHONGO_DESU + "\N{IDEOGRAPHIC FULL STOP} Next. OK",
    "Yes\N{IDEOGRAPHIC FULL STOP} No. OK",
    "Hi.\N{IDEOGRAPHIC SPACE}Next",
    "Hi\N{FULLWIDTH FULL STOP} Next",
    "Hi\N{SMALL FULL STOP} Next",
    "Hi\N{ARABIC QUESTION MARK} Next",
    "Hi\N{DEVANAGARI DANDA} Next",
    "Wow\N{DOUBLE EXCLAMATION MARK} Next",
    "Wow\N{INTERROBANG} Next",
    # White space.
    "One.\x1cTwo.\x1dThree.\x1eFour.\x1fFive",
    "One.\N{NEXT LINE}Two. Three",
    "Line one\rLine two. Three",
    "Line one.\r\nLine two\r\nThree",
    "One.\N{LINE SEPARATOR}Two\N{PARAGRAPH SEPARATOR}Three",
    "Hi.\N{NO-BREAK SPACE}Next",
    "Hi.\N{ZERO WIDTH SPACE}Next. Yes",
    "Hi.\tNext.\x0bThen.\x0cEnd",
    "\x1c\x1d\x1e\x1f",
    "\x1cHello.\x1f",
    "\N{NEXT LINE}Hello.\N{NEXT LINE}",
    "\n\n\n",
    "Hi!\n\n\nBye",
    "a\nb\nc",
    " . ",
    "Hi.\N{MONGOLIAN VOWEL SEPARATOR}Next. Yes",  # not white space since Unicode 6.3
    "One.\N{PARAGRAPH SEPARATOR}Two",
    "One!\N{EM QUAD}Two?\N{NARROW NO-BREAK SPACE}Three.\N{MEDIUM MATHEMATICAL SPACE}Four",
    "Ask DR.\x1cBrown. Then go",
    "Ask \N{LATIN CAPITAL LETTER I WITH DOT ABOVE}.E. Brown. Then go",  # lowercases to 6 characters
    "Ask \N{KELVIN SIGN}r. Brown. Then go",
    "Ask M\N{LATIN CAPITAL LETTER R WITH CARON}. Brown. Then go",
    "Ask Mr.. Brown. Then go",
    'Ask Mr." Brown. Then go',
    # A reply as a model streams it.
    "That sounds like a lovely day! I'm glad you went to the park with Mr. Lee.\n\n"
    "Did you see anything interesting there? For example, birds, dogs, e.g. a squirrel... "
    "Tell me more!",
]

LONG_SIZE = 4000


def _long(piece: str, end: str = "") -> str:
    return (piece * (LONG_SIZE // len(piece) + 1))[:LONG_SIZE] + end


LONG_REPLIES: dict[str, str] = {
    "a reply": _long(
        "That sounds like a lovely day! I'm glad you went to the park with Mr. Lee, e.g. to see "
        'the birds. Did you say "the big oak"? It is 3.5 metres wide... **Really** impressive.\n\n'
        "- First, tell me what you saw.\n- Then, tell me how you felt!\n"
    ),
    "CJK text": _long(CJK_REPLY),
    "abbreviations": _long(
        "We met Mr. Brown, Mrs. Green, Dr. White, Ms. Black, St. Paul vs. St. Peter, e.g. Ann, "
        "i.e. Bo, ",
        ". Done",
    ),
    "words without an end": _long("word "),
}

SPEAKABLE_EXTRAS: list[str] = [
    "**Great** job!",
    "# Tips:  `be`  and _do_",
    "Well done \N{CLAPPING HANDS SIGN} Ana!",
    "...",
    "\N{SLIGHTLY SMILING FACE}",
    "\N{WOMAN}\N{ZERO WIDTH JOINER}\N{PERSONAL COMPUTER} coder",
    "\N{WOMAN}\N{ZERO WIDTH JOINER}\N{PERSONAL COMPUTER}",
    "\N{HEAVY BLACK HEART}\N{VARIATION SELECTOR-16} love",
    "\N{HEAVY BLACK HEART}\N{VARIATION SELECTOR-16}",
    "\N{THUMBS UP SIGN}\N{EMOJI MODIFIER FITZPATRICK TYPE-4} ok",
    "\N{REGIONAL INDICATOR SYMBOL LETTER E}\N{REGIONAL INDICATOR SYMBOL LETTER S}",
    "1\N{VARIATION SELECTOR-16}\N{COMBINING ENCLOSING KEYCAP}",
    "#\N{VARIATION SELECTOR-16}\N{COMBINING ENCLOSING KEYCAP}",
    "\N{CIRCLED LATIN CAPITAL LETTER A} is a letter",
    "\N{CIRCLED LATIN CAPITAL LETTER A}",
    "\N{COPYRIGHT SIGN} 2026",
    "\N{TRADE MARK SIGN}",
    "20\N{DEGREE SIGN}C",
    "\N{EURO SIGN}5",
    "$5",
    "\N{SUPERSCRIPT TWO}",
    "\N{VULGAR FRACTION ONE HALF}",
    "\N{ROMAN NUMERAL TWELVE}",
    "\N{CIRCLED DIGIT ONE}",
    "\N{DINGBAT NEGATIVE CIRCLED DIGIT ONE}",
    "\N{PARENTHESIZED DIGIT ONE}",
    "\N{FULLWIDTH DIGIT ONE}",
    "\N{DEVANAGARI SIGN VISARGA}",
    KA_VISARGA,
    "e\N{COMBINING ACUTE ACCENT}",
    "\N{COMBINING ACUTE ACCENT}",
    "\N{UNDERTIE}",
    "a\N{UNDERTIE}b",
    NIHONGO_DESU,
    "\N{ARABIC-INDIC DIGIT ONE}\N{ARABIC-INDIC DIGIT TWO}",
    "\N{HANGUL SYLLABLE GA}",
    "\N{MODIFIER LETTER SMALL H}",
    "\N{MATHEMATICAL BOLD CAPITAL A}",
    "\N{OHM SIGN}",
    "\N{NUMERO SIGN}5",
    "\N{SQUARED LATIN CAPITAL LETTER A}",
    "\N{NEGATIVE SQUARED LATIN CAPITAL LETTER A}",
    "\N{BRAILLE PATTERN DOTS-1}",
    "\N{BLACK SQUARE}",
    "\N{WHITE MEDIUM STAR}",
    "\N{CHECK MARK}",
    "\N{CHECK MARK} Done",
    "\N{BLACK STAR}\N{BLACK STAR} five",
    "\N{EIGHTH NOTE} la la \N{EIGHTH NOTE}",
    "\N{PLACE OF INTEREST SIGN}",
    "\N{RIGHTWARDS ARROW}",
    "a \N{RIGHTWARDS ARROW} b",
    "\N{DOUBLE EXCLAMATION MARK}",
    "Hello \N{SLIGHTLY SMILING FACE}.",
    "\N{SLIGHTLY SMILING FACE}\N{SLIGHTLY SMILING FACE}\N{SLIGHTLY SMILING FACE}",
    "_",
    "__init__",
    "~~strike~~",
    "a~b",
    "`",
    "***",
    "# ",
    "#hashtag",
    "\x1c Hi \x1f",
    "Hi\N{NEXT LINE}there",
    "Hi\N{ZERO WIDTH SPACE}there",
    "\N{ZERO WIDTH SPACE}",
    "\N{IDEOGRAPHIC SPACE}",
    "",
    "   ",
    "\U0000e000",  # private use
    "\U0010ffff",  # a noncharacter
    "\U000e0041",  # a tag character
]

# ---------------------------------------------------------------- recording


def _check_the_plan_s_rules() -> None:
    word = re.compile(r"\w")
    space = re.compile(r"\s")
    for point in range(sys.maxunicode + 1):
        char = chr(point)
        alnum = char.isalnum()
        assert alnum == (unicodedata.category(char) in ALNUM_CATEGORIES), hex(point)
        assert (word.fullmatch(char) is not None) == (alnum or char == "_"), hex(point)
        assert (space.fullmatch(char) is not None) == char.isspace(), hex(point)


def _alnum_ranges() -> list[list[int]]:
    ranges: list[list[int]] = []
    for point in range(sys.maxunicode + 1):
        if 0xD800 <= point <= 0xDFFF:
            assert not chr(point).isalnum()
            continue
        if chr(point).isalnum():
            if ranges and ranges[-1][1] == point - 1:
                ranges[-1][1] = point
            else:
                ranges.append([point, point])
    return ranges


def _pystr() -> dict[str, Any]:
    _check_the_plan_s_rules()
    return {
        "alnum_ranges": _alnum_ranges(),
        "space": [point for point in range(sys.maxunicode + 1) if chr(point).isspace()],
        "split_strip": [
            {"text": text, "split": text.split(), "strip": text.strip()}
            for text in SPLIT_STRIP_TEXTS
        ],
    }


def _constants() -> dict[str, Any]:
    return {
        "CONVERSATION": prompts.CONVERSATION.template,
        "TOPIC": prompts.TOPIC.template,
        "CORRECTIONS": prompts.CORRECTIONS.template,
        "NATURALNESS": prompts.NATURALNESS,
        "ADVANCED_LEVELS": sorted(ADVANCED_LEVELS),
        "ABBREVIATIONS": sorted(sentences._ABBREVIATIONS),
    }


def _substitute() -> list[dict[str, Any]]:
    return [
        {
            "template": template,
            "values": [list(pair) for pair in values],
            "result": string.Template(template).substitute(dict(values)),
        }
        for template, values in SUBSTITUTE_CASES
    ]


def _substitute_refused() -> list[dict[str, Any]]:
    cases = []
    for template, values in SUBSTITUTE_REFUSED:
        try:
            string.Template(template).substitute(dict(values))
        except (KeyError, ValueError) as error:
            raised = type(error).__name__
        else:
            raise AssertionError(f"{template!r} is accepted: move it to SUBSTITUTE_CASES")
        cases.append(
            {
                "template": template,
                "values": [list(pair) for pair in values],
                "python_raises": raised,
                "safe": string.Template(template).safe_substitute(dict(values)),
            }
        )
    return cases


def _profile(level: str, explanations: str) -> LearnerProfile:
    return LearnerProfile.model_validate({"level": level, "explanations": explanations})


def _profile_json(profile: LearnerProfile) -> dict[str, str]:
    return profile.model_dump(mode="json")


def _messages(messages: list[ChatMessage]) -> list[dict[str, str]]:
    return [{"role": message.role, "content": message.content} for message in messages]


def _explanation_language() -> list[dict[str, Any]]:
    return [
        {
            "profile": _profile_json(profile),
            "native": native,
            "language": explanation_language(profile, native),
        }
        for level in LEVELS
        for explanations in EXPLANATIONS
        for native in NATIVES
        for profile in [_profile(level, explanations)]
    ]


def _reply_case(
    profile: LearnerProfile, topic: str | None, memory: str, history: str
) -> dict[str, Any]:
    messages = reply_messages(HISTORIES[history], profile, topic, memory)
    return {
        "profile": _profile_json(profile),
        "topic": topic,
        "memory": memory,
        "history": history,
        "messages": _messages(messages),
    }


def _reply_messages() -> list[dict[str, Any]]:
    cases = [
        _reply_case(_profile(level, explanations), topic, memory, history)
        for level in LEVELS
        for explanations in EXPLANATIONS
        for topic in TOPICS
        for memory in MEMORIES
        for history in ["short", "long"]
    ]
    extras: list[tuple[str | None, str, str]] = [
        *[(topic, MEMORY, "short") for topic in EXTRA_TOPICS],
        *[(topic, "", "empty") for topic in EXTRA_TOPICS],
        *[("travel", memory, "long") for memory in EXTRA_MEMORIES],
        *[(None, memory, "empty") for memory in EXTRA_MEMORIES],
        (None, "", "empty"),
        ("travel", MEMORY, "empty"),
    ]
    for level, explanations in [("B1", "native"), ("C2", "english")]:
        profile = _profile(level, explanations)
        cases += [_reply_case(profile, topic, memory, history) for topic, memory, history in extras]
    return cases


def _correction_messages() -> list[dict[str, Any]]:
    cases = []
    for level in LEVELS:
        for explanations in EXPLANATIONS:
            profile = _profile(level, explanations)
            for text, native in [(ORIGINAL, "es"), ("It cost $5 ${x} $$ \\1", "$x ${level}")]:
                messages = correction_messages(text, profile, native)
                cases.append(
                    {
                        "profile": _profile_json(profile),
                        "native": native,
                        "text": text,
                        "messages": _messages(messages),
                    }
                )
    return cases


def _has_surrogate(text: str) -> bool:
    return any(0xD800 <= ord(char) <= 0xDFFF for char in text)


def _fffd(text: str) -> str:
    return "".join("\N{REPLACEMENT CHARACTER}" if _has_surrogate(char) else char for char in text)


def _outcome(raw: str, original: str, *, lone: bool = False) -> dict[str, Any]:
    """`result` or `error`; `python_raises` for any other exception."""
    try:
        corrected, items = parse_correction(raw, original)
    except CorrectionParseError as error:
        return {"result": None, "error": str(error)}
    except (ValueError, RecursionError) as error:
        return {"result": None, "python_raises": type(error).__name__}
    dumped = [item.model_dump(mode="json") for item in items]
    texts = [corrected] + [value for item in dumped for value in item.values()]
    assert lone or not any(map(_has_surrogate, texts)), (raw, corrected, dumped)
    if lone:
        corrected = _fffd(corrected)
        dumped = [{key: _fffd(value) for key, value in item.items()} for item in dumped]
    return {"result": {"corrected": corrected, "items": dumped}, "error": None}


def _parse_correction() -> list[dict[str, Any]]:
    cases = []
    for raw, original in RAW_CASES:
        outcome = _outcome(raw, original)
        assert "python_raises" not in outcome, raw
        cases.append({"raw": raw, "original": original, **outcome})
    return cases


def _lone_surrogates() -> list[dict[str, Any]]:
    cases = []
    for raw, original in LONE_SURROGATE_CASES:
        outcome = _outcome(raw, original, lone=True)
        assert outcome["result"] is not None, raw
        cases.append({"raw": raw, "original": original, "result": outcome["result"]})
    return cases


def _generated(prefix: str, suffix: str, sizes: list[int], part: Any) -> dict[str, Any]:
    cases = []
    for size in sizes:
        outcome = _outcome(prefix + part(size) + suffix, ORIGINAL)
        assert "error" not in outcome or outcome["error"] is None, (size, outcome)
        cases.append(
            {
                "size": size,
                "result": outcome["result"],
                "python_raises": outcome.get("python_raises"),
            }
        )
    return {"prefix": prefix, "suffix": suffix, "original": ORIGINAL, "cases": cases}


def _strings_in(value: Any) -> list[str]:
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        return [text for item in value for text in _strings_in(item)]
    if isinstance(value, dict):
        return [text for item in value.values() for text in _strings_in(item)]
    return []


def _normalise() -> list[dict[str, str]]:
    texts: list[str] = []
    for raw, original in RAW_CASES:
        texts.append(original)
        start, end = raw.find("{"), raw.rfind("}")
        with contextlib.suppress(ValueError):
            texts += _strings_in(json.loads(raw[start : end + 1]))
    texts += [text for pair in NO_OP_PAIRS for text in pair] + NORMALISE_EXTRAS
    unique = [text for index, text in enumerate(texts) if texts.index(text) == index]
    return [
        {"text": text, "normalised": normalise(text)} for text in unique if not _has_surrogate(text)
    ]


def _abbreviation_texts() -> list[str]:
    texts = []
    for abbreviation in sorted(sentences._ABBREVIATIONS):
        for spelled in [abbreviation, abbreviation.capitalize(), abbreviation.upper()]:
            texts += [f"Ask {spelled} Brown. Then go", f"Hello {spelled}"]
    return texts


def _chunks(text: str, size: int | None) -> list[str]:
    if size is None:
        return [text]
    return [text[at : at + size] for at in range(0, len(text), size)]


def _chunking(text: str, size: int | None) -> dict[str, Any]:
    splitter = SentenceSplitter()
    pieces = _chunks(text, size)
    emitted = [
        [index, sentence] for index, piece in enumerate(pieces) for sentence in splitter.feed(piece)
    ]
    return {"chunk": size, "feeds": len(pieces), "emitted": emitted, "flush": splitter.flush()}


def _long_replies() -> list[dict[str, Any]]:
    cases = []
    for name, text in LONG_REPLIES.items():
        started = time.perf_counter()
        chunking = _chunking(text, 1)
        print(f"{name}: {len(text)} characters split in {time.perf_counter() - started:.2f} s")
        cases.append({"name": name, "text": text, "chunkings": [chunking]})
    return cases


def _splitter() -> list[dict[str, Any]]:
    cases = []
    differing = 0
    for text in SPLITTER_TEXTS + _abbreviation_texts():
        chunkings = [_chunking(text, size) for size in CHUNKS]
        spoken = {
            tuple(sentence for _, sentence in chunking["emitted"]) + tuple(chunking["flush"])
            for chunking in chunkings
        }
        differing += len(spoken) > 1
        cases.append({"text": text, "chunkings": chunkings})
    print(f"{differing} texts split differently with the chunk size")
    return cases


def _speakable(splitter: list[dict[str, Any]]) -> list[dict[str, Any]]:
    pieces = [
        sentence
        for case in splitter
        for chunking in case["chunkings"]
        for sentence in [s for _, s in chunking["emitted"]] + chunking["flush"]
    ] + SPEAKABLE_EXTRAS
    unique = [piece for index, piece in enumerate(pieces) if pieces.index(piece) == index]
    return [{"sentence": piece, "spoken": speakable(piece)} for piece in unique]


def _unique(items: list[Any], section: str) -> None:
    duplicates = [item for item in items if items.count(item) > 1]
    assert not duplicates, f"{section}: duplicates {duplicates}"


def record() -> None:
    _unique(RAW_CASES, "parse_correction")
    _unique(SPLITTER_TEXTS + _abbreviation_texts(), "splitter")
    _unique(SPEAKABLE_EXTRAS, "speakable")
    _unique(NORMALISE_EXTRAS, "normalise")
    _unique(SUBSTITUTE_CASES + SUBSTITUTE_REFUSED, "substitute")
    splitter = _splitter()
    golden = {
        "unicode_version": unicodedata.unidata_version,
        "pystr": _pystr(),
        "constants": _constants(),
        "substitute": _substitute(),
        "substitute_refused": _substitute_refused(),
        "explanation_language": _explanation_language(),
        "histories": {name: _messages(history) for name, history in HISTORIES.items()},
        "reply_messages": _reply_messages(),
        "correction_messages": _correction_messages(),
        "parse_correction": _parse_correction(),
        "lone_surrogates": _lone_surrogates(),
        "nesting": _generated(
            NESTING_PREFIX, NESTING_SUFFIX, NESTING_SIZES, lambda size: "[" * size + "]" * size
        ),
        "long_integers": _generated(
            INTEGER_PREFIX, INTEGER_SUFFIX, INTEGER_SIZES, lambda size: "9" * size
        ),
        "normalise": _normalise(),
        "splitter": splitter,
        "speakable": _speakable(splitter),
        "long_replies": _long_replies(),
    }
    text = json.dumps(golden, indent=1, ensure_ascii=False) + "\n"
    OUTPUT.write_text(text, encoding="utf-8")
    print(
        f"{len(text.encode()) // 1024} KiB: "
        f"{len(golden['reply_messages'])} reply prompts, "
        f"{len(golden['correction_messages'])} correction prompts, "
        f"{len(golden['parse_correction'])} answers, "
        f"{len(golden['normalise'])} normalised, "
        f"{len(golden['splitter'])} texts split, "
        f"{len(golden['speakable'])} speakable"
    )


if __name__ == "__main__":
    record()
