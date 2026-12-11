"""Record `pyyaml_scanner.json`: the tokens of PyYAML 6.0.3's pure-Python reader and scanner
(`reader.py`, `scanner.py`, `tokens.py`), as `yaml.scan(text, Loader=yaml.SafeLoader)` yields them,
for `services/api/tests/pyyaml_scanner.rs`.

Run from the repository root with the repository's virtual environment, then commit both files:

    .venv/bin/python -I services/api/tests/golden/record_pyyaml_scanner.py

The corpus is `record_pyyaml.py`'s, read from that file (which is not changed): each of its public
upper-case lists of `(name, text)` cases or of texts. Then this file's cases for the scanner's
edges. When `record_pyyaml.py`'s corpus changes, run this again.

Each text is scanned as `yaml.scan` scans it: `while loader.check_token(): yield loader.get_token()`
over a `SafeLoader`, here written out so that the reader's line is known when an exception that is
not a `YAMLError` escapes. `list(yaml.scan(text, Loader=yaml.SafeLoader))` must end the same way.

The sections:
- `versions`: PyYAML's and Python's.
- `ids`: each token kind's `id` in `tokens.py` (`"Scalar": "<scalar>"`, `"FlowMappingStart": "{"`).
- `libyaml_corpus`: `record_pyyaml.py`'s lists, each a section named by the list in lower case. A
  list of texts makes cases named by their place (`#3 'a: 1'`).
- `scanner_corpus`: this file's sections.
- `reader`: short texts walked by `Reader.forward()` one character at a time: `marks`, the mark
  before each step and after the last (`[index, line, column]`, 0-based), and `prefixes`,
  `prefix(n)` at the start for `n` from 0 to the length plus 2 (Python's slice of the text and the
  `'\\0'` the reader appends).

Each case of a corpus has `name`, `text`, then
- `tokens`: the tokens yielded, in order: all of them, or those yielded before the error. A token
  is `[id, start index, line, column, end index, line, column, fields...]`: its class's `id`
  (which `ids` names), its marks (0-based), then its fields: a directive's name and value, which is
  `null`, `{"version": [major, minor]}` (each `str(int(digits))`) or `{"tag": [handle, prefix]}`;
  an alias's or an anchor's value; a tag's handle (`null` for `!<...>` and a lone `!`) and suffix;
  a scalar's value, `plain` and `style` (`null` for plain, else `'`, `"`, `|` or `>`).
- `error`: `null`, or the exception's `class`, `yaml_error` (whether it is a `YAMLError`), and the
  attributes `frontmatter._load` reads: `problem`, `problem_mark`, `context`, `context_mark`
  (`null` where the exception has no such attribute, as `ReaderError`). An exception that is not a
  `YAMLError` (Python's `ValueError`, which escapes `_load`) also has its `str()` and `line`: the
  reader's 0-based line when it was raised. (A `YAMLError`'s `str()`, which `_load` does not read,
  is left out: `str` is `null`.)
- `lone_surrogates`: whether a scalar held a lone surrogate (`"\\ud800"` is `chr(0xD800)`). A Rust
  `String` cannot hold one, so each is recorded as U+FFFD, as `vt_contracts::python::text_of` reads
  one (ruling).
"""

import importlib.util
import json
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

import yaml
import yaml.reader

OUTPUT = Path(__file__).with_name("pyyaml_scanner.json")
TASK2 = Path(__file__).with_name("record_pyyaml.py")

Case = tuple[str, str]

BREAKS: list[tuple[str, str]] = [("nel", "\x85"), ("ls", "\u2028"), ("ps", "\u2029")]

# ---------------------------------------------------------------- the scanner's corpus

SIMPLE_KEYS: list[Case] = [
    ("ascii key of 1024", "k" * 1024 + ": v"),
    ("ascii key of 1025", "k" * 1025 + ": v"),
    ("non-ascii key of 1024", "\u00e9" * 1024 + ": v"),
    ("non-ascii key of 1025", "\u00e9" * 1025 + ": v"),
    ("astral key of 1024", "\U0001f600" * 1024 + ": v"),
    ("astral key of 1025", "\U0001f600" * 1025 + ": v"),
    ("key of 1020 then four spaces", "k" * 1020 + "    : v"),
    ("key of 1020 then five spaces", "k" * 1020 + "     : v"),
    ("single-quoted key of 1024", "'" + "k" * 1022 + "': v"),
    ("single-quoted key of 1025", "'" + "k" * 1023 + "': v"),
    ("double-quoted non-ascii key of 1025", '"' + "\u00e9" * 1023 + '": v'),
    ("flow mapping key of 1024", "{" + "k" * 1024 + ": v}"),
    ("flow mapping key of 1025", "{" + "k" * 1025 + ": v}"),
    ("flow sequence key of 1025", "[" + "k" * 1025 + ": v]"),
    ("nested key of 1025", "a:\n  " + "k" * 1025 + ": v"),
    ("required key of 1024", "a: 1\n" + "k" * 1024 + ": v"),
    ("required key of 1025", "a: 1\n" + "k" * 1025 + ": v"),
    ("required nested key of 1025", "a:\n  b: 1\n  " + "k" * 1025 + ": v"),
    ("key of 1024 after an anchor", "&a " + "k" * 1021 + ": v"),
    ("key of 1025 after an anchor", "&a " + "k" * 1022 + ": v"),
    ("key of 1025 after a tag", "!!str " + "k" * 1019 + ": v"),
    ("flow collection key of 1025", "[" + "k" * 1022 + "]: v"),
    ("required key on two lines", "a: 1\nb\nc: 2"),
    ("required key before a nel", "a: 1\nb\x85c: 2"),
    ("required key before the end", "a: 1\nb"),
    ("required key before a flow end", "a: 1\nb ]"),
    ("key on two lines", "a\nb: 1"),
    ("flow key on two lines", "{a\n: 1}"),
    ("flow sequence key on two lines", "[a\n: b]"),
    ("two keys on one line", "a: b c: d"),
    ("key after a quoted scalar", "'a' b: c"),
    ("alias key", "*a : b"),
    ("alias key without a space", "*a: b"),
    ("anchor and tag before a key", "&a !!str k: v"),
    ("flow sequence as a key", "[a]: b"),
    ("flow mapping as a key", "{a: b}: c"),
    ("flow key over two lines", "[a,\n b]: c"),
    ("explicit key then a simple key", "? a\nb: c"),
    ("value without a key", ": a"),
    ("nested value without a key", "a:\n  : b"),
    ("key in a sequence entry", "- a: b\n  c: d"),
    ("key after a block entry on one line", "- - a: b"),
    ("crlf between key and value", "a\r\n: b"),
    ("ls between key and value", "a\u2028: b"),
    ("quoted key then value on the next line", "'a'\n: b"),
    ("key in flow after a comma", "[a, b: c, d]"),
    ("flow mapping keys without values", "{a, b, c: d}"),
    ("adjacent flow value", '{"a":b}'),
]

TABS: list[Case] = [
    ("tab after spaces before a key", "  \ta: 1"),
    ("tab indentation in a mapping", "a:\n  b: 1\n\tc: 2"),
    ("tab after a block entry", "- a\n-\tb"),
    ("tab before a block entry", "\t- a"),
    ("tab after a key indicator", "?\ta"),
    ("tab before a value indicator", "a\t: 1"),
    ("tab before a comment", "a: 1\t# c"),
    ("tab in a plain continuation", "a: b\n\tc"),
    ("tab after spaces in a plain continuation", "a: b\n  \tc"),
    ("tab ending a plain scalar", "a: b\t\nc: d"),
    ("tabs around a plain word", "a: \tb"),
    ("tab in single quotes", "'a\tb'"),
    ("tabs folded in single quotes", "'a\t\n\tb'"),
    ("tabs folded in double quotes", '"a \t\n \t b"'),
    ("tab in literal indentation", "a: |\n\tx"),
    ("tab after literal indentation", "a: |\n  \tx\n  y"),
    ("tab in folded content", "a: >\n  x\n  \ty\n  z"),
    ("tab line in a literal", "a: |\n  x\n\t\n  y"),
    ("tab after a block scalar header", "a: |\t\n  x"),
    ("tab after a block scalar header and a space", "a: | \t\n  x"),
    ("tab after a directive", "%YAML 1.1\t\n---"),
    ("tab after a document start", "---\tx"),
    ("tab after a document end", "...\t"),
    ("tab after an anchor", "&a\tb"),
    ("tab after an alias", "*a\t"),
    ("tab after a tag", "!!str\tx"),
    ("tab after a lone tag", "!\tx"),
    ("tab before a flow end", "[a\t]"),
    ("tab after a flow start", "[\ta]"),
    ("tab after a flow entry", "{a: 1,\tb: 2}"),
    ("tab in a comment", "# a\tb\nc: d"),
]

_HEADERS: list[str] = [
    "|-",
    "|+",
    "|1",
    "|2",
    "|9",
    "|1-",
    "|1+",
    "|-1",
    "|+1",
    "|0",
    "|-0",
    "|+0",
    "|0-",
    "|10",
    "|+-",
    "|-+",
    "|--",
    "|1 # c",
    "|# c",
    "| # c",
    "|  ",
    "|x",
    "| x",
    "|-x",
    "|1x",
    ">-",
    ">+",
    ">2",
    ">2-",
    ">-2",
    ">0",
    ">+9",
    ">\u00e9",
]

BLOCK_SCALARS: list[Case] = [
    *((f"header {header!r}", f"a: {header}\n  x\n\n") for header in _HEADERS),
    ("literal at the top", "|\n x"),
    ("folded at the top", ">\n x"),
    ("literal at the top with no indentation", "|\nx"),
    ("literal at the top with an indicator", "|1\n x\n  y"),
    ("literal in a sequence", "- |\n  x\n- >\n  y"),
    ("literal in a sequence with an indicator", "- |1\n  x"),
    ("nested literal with an indicator", "a:\n  b: |2\n      x"),
    ("literal more indented lines", "a: |\n  x\n   y\n  z\n"),
    ("literal leading empty lines", "a: |\n\n\n  x"),
    ("literal lines of spaces", "a: |\n  \n  x"),
    ("literal longer line of spaces first", "a: |\n    \n  x"),
    ("literal keep with only breaks", "a: |+\n\n"),
    ("literal strip with nothing", "a: |-\n"),
    ("literal a space line inside", "a: |\n  x\n \n  y"),
    ("literal comment line ends it", "a: |\n  x\n# comment\n  y"),
    ("literal comment-like content", "a: |\n  x\n  # not a comment"),
    ("literal header comment", "a: | # comment\n  x"),
    ("literal then document end", "a: |\n  x\n...\n"),
    ("literal then document start", "a: |\n  x\n---\n"),
    ("literal after a document start", "--- |\n  x\n"),
    ("literal content at one space", "a: |\n x\n  y"),
    ("literal strip with an indicator", "a: |2-\n  x\n\n"),
    ("literal crlf", "a: |\n  x\r\n  y"),
    ("literal cr", "a: |\n  x\ry"),
    ("literal keep of every break", "a: |+\n  x\x85\u2028\u2029\r\n"),
    ("literal ending the stream with spaces", "a: |\n  x\n  "),
    ("literal less indented then key", "a: |\n    x\n  y\nb: c"),
    ("literal of a sequence entry less indented", "- |\n x\n- y"),
    ("folded keep", "a: >+\n  x\n\n\n"),
    ("folded strip with leading empty lines", "a: >-\n\n  x\n\n"),
    ("folded rules", "a: >\n  a\n  b\n\n  c\n   d\n  e\n\n\n  f"),
    ("folded leading empty line", "a: >\n\n  x"),
    ("folded nel", "a: >\n  x\x85  y\n"),
    ("folded ls", "a: >\n  x\u2028  y\n"),
    ("folded ps", "a: >\n  x\u2029  y\n"),
    ("folded crlf", "a: >\r\n  x\r\n  y\r\n"),
    ("folded spaces before more indented", "a: >\n  x\n\n    y\n  z"),
    ("folded trailing spaces", "a: >\n  x  \n  y"),
    ("block scalar in flow is refused", "[|]"),
    ("folded in flow is refused", "{a: >}"),
    # explicit indentation against the indentation at each depth
    ("indicator 2 under a nested key", "a:\n  b: |2\n     x\n    y"),
    ("indicator 1 in a nested sequence", "- - |1\n    x"),
    ("indicator 3 strip in a sequence under a key", "a:\n  - |3-\n      x\n\n"),
    ("indicator 2 in an explicit key", "? |2\n   x\n: v"),
    ("indicator 2 keep with breaks and spaces", "a: |2+\n  x\n\n  \n"),
    ("folded indicator 2 in a sequence", "- >2\n   x\n  y"),
    ("indicator deeper than the content", "a:\n  b: |4\n    x"),
    # chomping with every break at the end
    ("keep then ls and ps", "a: |+\n  x\u2028\u2029"),
    ("strip then two nels", "a: |-\n  x\x85\x85"),
    ("keep folded then two crs", "a: >+\n  x\r\r"),
    ("clip then a cr", "a: |\n  x\r"),
    ("keep then crlf and ls", "a: |+\n  x\r\n\u2028"),
    ("strip then ps", "a: >-\n  x\u2029"),
    # at the very end, with no break
    ("folded at the end with no break", "a: >\n  x"),
    ("keep at the end with no break", "a: |+\n  x"),
    ("header at the end", "a: |"),
    ("header and indicator at the end", "a: |2-"),
    # tabs leading folded lines
    ("folded tab-led line at the indentation", "a: >-\n\tx"),
    ("folded tab-led lines", "a: >\n  x\n  \ty\n\tz"),
    ("folded tab then a normal line", "a: >\n  \tx\n  y\n  z"),
]

QUOTED: list[Case] = [
    *((f"escape {char!a}", f'"\\{char}"') for char in '0abt\tnvfre "\\/N_LP'),
    ("escape hex", '"\\x41\\x7e\\xe9\\xaF"'),
    ("escape u", '"\\u00e9\\u20AC\\uFEFF\\u2028\\u0000"'),
    ("escape big u", '"\\U0001F600\\U0010FFFF\\U00000041"'),
    ("escape hex then digits", '"\\x415"'),
    ("escape u then digits", '"\\u12345"'),
    ("escapes in a key", '"\\t\\x41": "\\N"'),
    ("escape q", '"\\q"'),
    ("escape single quote", '"\\\'"'),
    ("escape e acute", '"\\\u00e9"'),
    ("escape astral", '"\\\U0001f600"'),
    ("escape no-break space", '"\\\u00a0"'),
    ("escape at the end of the stream", '"\\'),
    ("escape x alone", '"\\x"'),
    ("escape x one digit", '"\\x4"'),
    ("escape x one digit then g", '"\\x4g"'),
    ("escape x not hex", '"\\xZZ"'),
    ("escape u short", '"\\u12"'),
    ("escape big u short", '"\\U0001F60"'),
    ("escape big u alone", '"\\U"'),
    ("escape x at the end of the stream", '"\\x'),
    # Python keeps these lone surrogates; the Rust token holds U+FFFD (ruling)
    ("escape lone high surrogate", '"\\ud800"'),
    ("escape lone low surrogate", '"a\\uDFFFb"'),
    ("escape surrogate pair as two escapes", '"\\ud83d\\ude00"'),
    ("escape surrogates in big u", '"\\U0000D800"'),
    # escaped line breaks
    ("escaped lf", '"a\\\nb"'),
    ("escaped crlf", '"a\\\r\nb"'),
    ("escaped cr", '"a\\\rb"'),
    ("escaped nel", '"a\\\x85b"'),
    ("escaped ls", '"a\\\u2028b"'),
    ("escaped ps", '"a\\\u2029b"'),
    ("escaped break then an empty line", '"a\\\n\n b"'),
    ("escaped break then spaces and tabs", '"a\\\n  \t b"'),
    # folding
    ("double folds a space", '"a \n b"'),
    ("double keeps two breaks", '"a\n\n\nb"'),
    ("double folds tabs and spaces", '"a \t \n \t b"'),
    ("double crlf", '"a\r\nb"'),
    ("double ls", '"a\u2028b"'),
    ("double spaces around ps", '"a \u2029 b"'),
    ("double two nels", '"a\x85\x85b"'),
    ("double trailing spaces at the end", '"a  "'),
    ("double leading break", '"\n a"'),
    # document separators inside quotes
    ("single document start inside", "'a\n---\nb'"),
    ("single document end inside", "'a\n...\nb'"),
    ("double document start then text", '"a\n--- b"'),
    ("double document start glued to text", '"a\n---b"'),
    ("single document end before the quote", "'a\n...'"),
    ("double document start before the quote", '"a\n---"'),
    ("double document start after an empty line", '"a\n\n---\n"'),
    ("double document start after an escaped break", '"a\\\n---\n"'),
    # unclosed
    ("single unclosed after a break", "'abc\n"),
    ("single lone quote", "'"),
    ("double lone quote", '"'),
    ("single unclosed after empty lines", "'a\n\n"),
    ("double unclosed after spaces", '"a   '),
    # single-quoted
    ("single doubled quote", "'a''b'"),
    ("single only a quote", "''''"),
    ("single backslash", "'a\\b'"),
    ("single double quote", "'a\"b'"),
    ("single folded", "'a\n  b'"),
    ("single empty line", "'a \n\n b'"),
    ("single nel", "'a\x85b'"),
    ("single cr", "'a\rb'"),
    ("single quote at a break", "'a'\n'b'"),
    # around quotes
    ("single then text", "'a'b"),
    ("double then text", '"a"b'),
    ("double then a comment", '"a" # c'),
    ("double then a glued comment", '"a"#c'),
    ("quoted key", "'a': b"),
    ("double-quoted key with a space", '"a" : b'),
    ("quoted scalars in flow", "['a', \"b\", 'c''d']"),
    # the document separator check, wherever the reader stands after a break
    ("indented dashes are not a separator", '"a\n --- b"'),
    ("tab then dashes are not a separator", '"a\n\t---\n"'),
    ("dashes after an ls are a separator", '"a\u2028--- b"'),
    ("dots after a nel are a separator", "'a\x85...'"),
    ("dots after a bom are not a separator", '"a\n\ufeff... b"'),
    ("dashes after a cr are a separator", "'a\r---\rb'"),
    # escaped line breaks, then blank lines
    ("escaped break then two empty lines", '"a\\\n\n\n b"'),
    ("escaped crlf then empty crlf lines", '"a\\\r\n\r\n b"'),
    ("escaped ls then an empty ls line", '"a\\\u2028\u2028b"'),
    ("escaped break then spaces only", '"a\\\n   "'),
    # escapes at the very end of the text
    ("u escape at the end", '"\\u'),
    ("big u escape at the end", '"\\U'),
    ("big u escape cut at the end", '"\\U0000'),
    ("u escape cut by the quote", '"\\u00"'),
]

TAGS_AND_URIS: list[Case] = [
    ("primary tag", "!foo x"),
    ("secondary tag", "!!str x"),
    ("non-specific tag", "! x"),
    ("verbatim tag", "!<tag:yaml.org,2002:str> x"),
    ("verbatim bang", "!<!> x"),
    ("verbatim empty", "!<> x"),
    ("verbatim unclosed", "!<a x"),
    ("verbatim then text", "!<a>b x"),
    ("verbatim with a tab", "!<a\tb> x"),
    ("verbatim escapes", "!<%C3%A9> x"),
    ("verbatim bad utf-8", "!<%FF> x"),
    ("verbatim short escape", "!<a%2"),
    ("named handle", "!e!foo x"),
    ("named handle without suffix", "!e! x"),
    ("named handle at the end", "!e!"),
    ("secondary handle at the end", "!!"),
    ("lone bang at the end", "!"),
    ("bangs in the suffix", "!a!b!c x"),
    ("tag then space", "!a b"),
    ("tag with a comma", "!a,b x"),
    ("tag in flow takes the bracket", "[!a]"),
    ("tag in flow with a comma", "[!a,b]"),
    ("tag with a brace", "!a{b} x"),
    ("tag with a hash", "!a#b x"),
    ("tag of non-ascii", "!\u00e9 x"),
    ("handle of non-ascii", "!\u00e9!x y"),
    ("handle with underscore and dash", "!a_b-c!x y"),
    ("handle then a space", "!a b!c"),
    ("handle ended by a semicolon", "!a-;/?:@&=+$,_.!~*'()[]%41 x"),
    ("suffix of every uri character", "!!a-;/?:@&=+$,_.!~*'()[]%41 x"),
    ("secondary tag glued to an anchor sign", "!!str&a x"),
    ("tag before a nel", "!!str\x85x"),
    ("tag before an ls", "!!str\u2028x"),
    ("tag before a cr", "!!str\rx"),
    ("tag before the end", "!!str"),
    # escapes
    ("escape of e acute", "!%C3%A9 x"),
    ("escape of a space", "!a%20b x"),
    ("escapes of letters", "!%41%42 x"),
    ("escape of a percent", "!%2541 x"),
    ("escape of the euro sign", "!%e2%82%ac x"),
    ("escape of an astral character", "!%F0%9F%98%80 x"),
    ("escape of a nul", "!%00 x"),
    ("escapes between letters", "!a%C3%A9b%41c x"),
    # bad utf-8
    ("utf-8 cut short", "!%C3 x"),
    ("utf-8 bad continuation", "!%C3%28 x"),
    ("utf-8 bad start ff", "!%FF x"),
    ("utf-8 bad start 80", "!%80 x"),
    ("utf-8 overlong", "!%C0%80 x"),
    ("utf-8 three bytes cut short", "!%E2%82 x"),
    ("utf-8 three bytes bad continuation", "!%E2%82%28 x"),
    ("utf-8 surrogate", "!%ED%A0%80 x"),
    ("utf-8 past unicode", "!%F4%90%80%80 x"),
    ("utf-8 four bytes cut short", "!%F0%9F%98 x"),
    ("utf-8 cut short after a letter", "!a%41%C3 x"),
    ("utf-8 bad after a good character", "!%41%C3%A9%FF x"),
    ("utf-8 cut short before a letter", "!a%C3b x"),
    ("utf-8 good then cut short", "!%C3%A9%C3 x"),
    ("utf-8 bad in a named handle's suffix", "!e!%FF x"),
    ("utf-8 bad on line 2", "a: 1\nb: !%C3%28 x"),
    # bad hex
    ("escape not hex", "!%ZZ x"),
    ("escape one digit", "!%4 x"),
    ("escape no digit", "!% x"),
    ("escape at the end", "!%"),
    ("escape one digit at the end", "!%4"),
    ("escape one digit then g", "!%4g x"),
    ("escape of non-ascii", "!%\u00e9 x"),
    # escapes mixed with URI characters, and a character split across two runs
    ("a character split by a letter", "!%C3x%A9 v"),
    ("a character split by a slash", "!%C3/%A9 v"),
    ("letters between escape runs", "!a%41%42b%43 v"),
    ("an escape run after a letter", "!%41a%42 v"),
    ("escapes after a named handle", "!a!%C3%A9 v"),
    ("bad utf-8 after a secondary handle", "!!%FF v"),
    ("verbatim escapes and a space", "!<%C3%A9%20x> v"),
    ("verbatim bang and an escape", "!<!%41> v"),
    ("verbatim cut short utf-8", "!<a%C3>"),
    # handles
    ("named handle alone then a value", "!a! v"),
    ("no closing bang", "!a v"),
    ("lone bang then a value", "! v"),
    ("lone bang then a tab", "!\tv"),
    ("handle with a tab before the bang", "!a\tb!c v"),
]

DIRECTIVES: list[Case] = [
    ("yaml", "%YAML 1.1\n---"),
    ("yaml 1.2", "%YAML 1.2\n--- x"),
    ("yaml with spaces", "%YAML   1.1   \n---"),
    ("yaml with a comment", "%YAML 1.1 # c\n---"),
    ("yaml with a glued comment", "%YAML 1.1#c\n---"),
    ("yaml leading zeros", "%YAML 01.002\n---"),
    ("yaml zeros", "%YAML 0.0\n---"),
    ("yaml many zeros", "%YAML 0000.00000\n---"),
    ("yaml without a dot", "%YAML 00\n"),
    ("yaml without a minor", "%YAML 1.\n"),
    ("yaml without a major", "%YAML .1"),
    ("yaml three numbers", "%YAML 1.1.1"),
    ("yaml letter minor", "%YAML 1.x"),
    ("yaml letter major", "%YAML x.1"),
    ("yaml alone", "%YAML"),
    ("yaml then a break", "%YAML\n"),
    ("yaml tab before", "%YAML\t1.1"),
    ("yaml tab after", "%YAML 1.1\t"),
    ("yaml then text", "%YAML 1.1 x"),
    ("yaml fullwidth digit", "%YAML \uff11.1"),
    ("yaml comma", "%YAML 1,1"),
    ("yaml crlf", "%YAML 1.1\r\n---"),
    ("yaml nel", "%YAML 1.1\x85--- x"),
    ("yaml ls", "%YAML 1.1\u2028--- x"),
    ("yaml of 4300 digits", "%YAML " + "1" * 4300 + ".1\n---"),
    ("yaml minor of 4300 digits", "%YAML 1." + "2" * 4300 + "\n---"),
    ("yaml twice", "%YAML 1.1\n%YAML 1.2\n---"),
    ("tag primary", "%TAG ! tag:yaml.org,2002:\n---"),
    ("tag secondary", "%TAG !! tag:x,2000:\n---"),
    ("tag named", "%TAG !e! tag:e.com,2000:app/\n---"),
    ("tag local prefix", "%TAG !e! !\n---"),
    ("tag escaped prefix", "%TAG !e! %C3%A9\n---"),
    ("tag prefix cut short", "%TAG !e! %C3\n---"),
    ("tag prefix bad hex", "%TAG !e! %ZZ\n---"),
    ("tag handle then a break", "%TAG !e!\n---"),
    ("tag empty prefix", "%TAG !e! \n---"),
    ("tag unclosed handle", "%TAG !e x\n"),
    ("tag handle without a bang", "%TAG e! x"),
    ("tag handle glued to the prefix", "%TAG !e!x y"),
    ("tag then text", "%TAG ! ! extra"),
    ("tag with a comment", "%TAG ! a # c\n---"),
    ("tag prefix glued to a comment", "%TAG ! a#c"),
    ("tag handle of non-ascii", "%TAG !\u00e9! x"),
    ("tag prefix then a tab", "%TAG ! x\t"),
    ("tag tab before", "%TAG\t! x"),
    ("tag alone", "%TAG"),
    ("tag handle alone", "%TAG !"),
    ("tag handle and a space", "%TAG ! "),
    ("tag secondary handle and a space", "%TAG !! "),
    ("tag handle of every kind", "%TAG !a-_9! x"),
    ("tag and yaml", "%YAML 1.1\n%TAG ! x\n--- a"),
    ("unknown", "%FOO"),
    ("unknown with words", "%FOO bar baz # c\n---"),
    ("unknown name characters", "%FOO-bar_9 x"),
    ("unknown then a tab", "%foo\tx"),
    ("name of non-ascii", "%\u00e9"),
    ("name empty", "%"),
    ("name empty then a break", "%\n"),
    ("name glued to a number", "%YAML1.1"),
    ("name glued to text", "%TAGx"),
    ("name of one letter", "%a"),
    ("indented", " %YAML 1.1"),
    ("after a plain line", "a\n%YAML 1.1"),
    ("after a mapping", "a: 1\n%YAML 1.1\n---"),
    ("after a document start", "--- %YAML"),
    ("unknown ended by a nel comment", "%FOO # c\x85---"),
    ("after a document end", "a\n...\n%YAML 1.1\n---\nb"),
    # leading zeros at the digit limit: CPython counts them
    ("yaml major of 4300 zeros", "%YAML " + "0" * 4300 + ".1\n---"),
    ("yaml major of 4299 zeros and a one", "%YAML " + "0" * 4299 + "1.1\n---"),
    ("yaml minor of 4300 zeros", "%YAML 1." + "0" * 4300 + "\n---"),
    # names and comments
    ("name of dashes and underscores", "%A-B_c d"),
    ("unknown glued to a comment", "%FOO#c"),
    ("unknown then a comment", "%FOO # c\n---"),
    ("unknown then a tab and a comment", "%FOO\t# c"),
    ("unknown with words then a comment", "%FOO a b # c\n--- x"),
]

BYTE_ORDER_MARKS: list[Case] = [
    ("bom then a break", "\ufeff\n"),
    ("bom then a letter", "\ufeffa"),
    ("bom twice alone", "\ufeff\ufeff"),
    ("bom three times then an error", "\ufeff\ufeff\ufeffa: ["),
    ("bom then a space", "\ufeff a: 1"),
    ("bom then a tab", "\ufeff\ta"),
    ("bom before a colon", "a\ufeff: 1"),
    ("bom ending a plain scalar", "a: 1\ufeff"),
    ("bom after a space", "a: 1 \ufeff"),
    ("bom in a sequence entry", "- \ufeff"),
    ("bom in flow", "[\ufeff]"),
    ("bom as a flow key", "{\ufeff: 1}"),
    ("bom in single quotes", "'\ufeff'"),
    ("bom through an escape", '"\\uFEFF"'),
    ("bom in a literal at the top", "|\n \ufeff\n"),
    ("bom starting literal content", "a: |\n  \ufeffx"),
    ("bom ending an anchor", "&a\ufeff"),
    ("bom ending a lone tag", "!\ufeff x"),
    ("bom ending a tag", "!a\ufeff x"),
    ("bom ending a directive", "%YAML 1.1\ufeff"),
    ("bom in a comment", "#\ufeff comment\na"),
    ("bom after a document start", "---\ufeff"),
    ("bom before two document starts", "\ufeff---\n---"),
    ("two boms before a document start", "\ufeff\ufeff---"),
    ("bom after a document end", "...\ufeff"),
    ("bom before a document start on line 2", "a\n\ufeff---"),
    ("bom at the start of a continuation", "a: b\n\ufeff c"),
    ("bom at the start of a nested key", "a:\n  \ufeffb: 1"),
    ("bom in indentation", "a:\n\ufeff  b: 1"),
    ("bom before a block entry", "\ufeff- a"),
    ("bom before a block entry on line 2", "- a\n\ufeff- b"),
    ("bom then a crlf", "\ufeff\r\na: 1"),
    ("bom after a crlf", "a: 1\r\n\ufeffb: [\r\n"),
]

LINE_BREAKS: list[Case] = [
    # CR-only line ends
    ("cr mapping", "a: 1\rb: 2\r"),
    ("cr nested mapping", "a:\r  b: 1\r  c: 2\rd: 3"),
    ("cr sequence", "- a\r- b\r"),
    ("cr literal", "a: |\r  x\r  y\r"),
    ("cr folded", "a: >\r  x\r  y\r\r  z\r"),
    ("cr single quotes", "a: 'x\r  y'\r"),
    ("cr double quotes", 'a: "x\r\r  y"\r'),
    ("cr plain", "a: x\r  y\r"),
    ("cr flow", "[a,\rb]\r"),
    ("cr comment", "# c\ra: 1\r"),
    ("cr documents", "%YAML 1.1\r---\ra\r...\r"),
    ("cr empty line", "a: 1\r\rb: 2"),
    ("cr only", "\r\r\r"),
    ("cr then an error", "a: [\r"),
    ("cr first", "\ra"),
    ("cr last", "a\r"),
    ("crlf then cr", "a: 1\r\n\rb: 2"),
    ("lf then cr", "a: 1\n\rb: 2"),
    ("cr then crlf", "a: 1\r\r\nb: 2"),
    ("cr error marks", "a: 1\rb: 2\rc: d: e"),
    # NEL, LS and PS in each place
    *((f"{name} mapping", f"a: 1{char}b: 2{char}") for name, char in BREAKS),
    *((f"{name} literal", f"a: |{char}  x{char}  y{char}") for name, char in BREAKS),
    *((f"{name} folded", f"a: >{char}  x{char}  y{char}{char}  z") for name, char in BREAKS),
    *((f"{name} plain continued", f"a: x{char}  y") for name, char in BREAKS),
    *((f"{name} plain twice", f"x{char}{char}y") for name, char in BREAKS),
    *((f"{name} single quotes", f"'x{char}y'") for name, char in BREAKS),
    *((f"{name} double quotes twice", f'"x{char}{char}y"') for name, char in BREAKS),
    *((f"{name} sequence", f"- a{char}- b") for name, char in BREAKS),
    *((f"{name} nested mapping", f"a:{char}  b: 1") for name, char in BREAKS),
    *((f"{name} document start", f"%YAML 1.1{char}--- x") for name, char in BREAKS),
    *((f"{name} comment", f"# c{char}a") for name, char in BREAKS),
    *((f"{name} between key and colon", f"a{char}: b") for name, char in BREAKS),
    *((f"{name} then an error", f"a{char}b: c: d") for name, char in BREAKS),
    *((f"{name} ending a document start", f"---{char}a") for name, char in BREAKS),
    *((f"{name} ending a document end", f"a\n...{char}") for name, char in BREAKS),
    *((f"{name} in flow", f"[a,{char}b]") for name, char in BREAKS),
    # every break in one text
    (
        "every break then an error",
        "a: 1\r\nb: 2\x85c: 3\u2028d: 4\u2029e: 5\rf: 6\ng: [",
    ),
    ("every break in a literal", "a: |\n  v\r  w\r\n  x\x85  y\u2028  z\u2029  end"),
    ("every break in a folded scalar", "a: >\n  v\r  w\r\n  x\x85  y\u2028  z\u2029  end"),
    ("every break in a plain scalar", "a: v\r  w\r\n  x\x85  y\u2028  z\u2029  end"),
    ("every break in double quotes", '"v\r w\r\n x\x85 y\u2028 z\u2029 end"'),
    ("vertical tab and form feed are not breaks", "a: x\x0by\x0cz"),
]

FOUND_CHARACTERS: list[Case] = [
    *(
        (f"anchor ending in U+{ord(char):04X}", f"&a{char}")
        for char in (
            "'\"\\#;~\u00e9\u4e2d\U0001f600"
            "\xa0\xad\u200b\u3000\ufeff\u0378\ue000\ufffd\U000e0001\U0010ffff\U0001fffe"
        )
    ),
    ("alias ending in a quote", "*a'"),
    ("alias ending in a backslash", "*a\\"),
    ("alias of non-ascii", "*\u00e9"),
    *(
        (f"hex escape ended by U+{ord(char):04X}", f'"\\x{char}"')
        for char in "\n\r\x85\u2028\u2029\t 'g\u00e9\U0001f600\ufeff\xa0"
    ),
    *(
        (f"unknown escape U+{ord(char):04X}", f'"\\{char}"')
        for char in "q\u00e9\U0001f600\xa0\u200b\ue000\U000e0001\u0378\ufeff#1X"
    ),
    *((f"no token starts with U+{ord(char):04X}", f"a: {char}") for char in ["%", "@", "`", "\t"]),
    ("no token starts with a bar in flow", "[|]"),
    ("no token starts with a greater-than in flow", "[>]"),
    ("no token starts with a percent in flow", "[%]"),
    ("a percent inside a plain scalar", "a %"),
    *(
        (f"directive name ended by U+{ord(char):04X}", f"%a{char}")
        for char in ["\u00e9", "\t", "'", ".", "\U0001f600", "\u200b"]
    ),
    ("tag suffix ended by a quote", '!a" x'),
    ("tag suffix ended by a non-ascii letter", "!a\u00e9 x"),
    ("block scalar header ended by an astral character", "|\U0001f600"),
    ("block scalar line ended by a quote", "| '"),
]

PLAIN_SCALARS: list[Case] = [
    ("words", "a b c"),
    ("two spaces", "a  b"),
    ("top-level continuation", "a\n b\n c"),
    ("hash after a space", "a #b"),
    ("hash glued", "a#b"),
    ("comment after a value", "a: b #c\n"),
    ("dash glued", "-a"),
    ("lone dash", "-"),
    ("two dashes", "--"),
    ("three dashes glued", "---a"),
    ("dots glued", "...a"),
    ("question glued", "?a"),
    ("colon glued", ":a"),
    ("colon inside", "a:b"),
    ("value with a colon inside", "a: b:c"),
    ("value dash glued", "a: -b"),
    ("value question glued", "a: ?b"),
    ("value colon glued", "a: :b"),
    ("flow colon inside", "[a:b]"),
    ("flow colon then space", "[a: b]"),
    ("flow mapping colon inside", "{a:b}"),
    ("flow question inside", "[a?b]"),
    ("flow comma inside", "[a,b]"),
    ("flow brace after", "{a}b"),
    ("flow dash glued", "[-a]"),
    ("flow dash and space", "[- a]"),
    ("flow question glued", "[?a]"),
    ("flow colon glued", "[:a]"),
    ("flow hash glued", "[a#b]"),
    ("flow hash after a space", "[a #b]"),
    ("flow colon before a bracket", "[a:]"),
    ("flow colon before a comma", "[a:,b]"),
    ("flow colon before a brace", "{a:{b}}"),
    ("document start ends it", "a\n---\nb"),
    ("document start with text ends it", "a\n--- b"),
    ("document end ends it", "a\n...\nb"),
    ("glued dashes do not end it", "a\n---b"),
    ("indented dashes do not end it", "a\n  ---"),
    ("indented dashes in a value", "a: b\n  ---\n"),
    ("comment line inside", "a: x\n#c\n  y"),
    ("empty lines inside", "a: x\n\n\n  y"),
    ("trailing spaces before a break", "a: x \n  y"),
    ("trailing spaces and an empty line", "a: x  \n\n  y"),
    ("quote then comment", "a: 'x' # c"),
    ("percent at line start", "%a"),
    ("at sign inside", "a: b@c"),
    ("backtick inside", "a: b`c"),
    ("percent inside", "a: b%c"),
    ("tag sign", "a: !b"),
    ("anchor sign", "a: &b"),
    ("alias sign", "a: *b"),
    ("bar", "a: |b"),
    ("greater-than", "a: >b"),
    ("bar inside", "a: b|c"),
    ("quote inside", "a: b'c"),
    ("double quote inside", 'a: b"c'),
    ("comma in block", "a: b,c"),
    ("comma in flow", "[a, b,c]"),
    ("brackets in block", "a: b]c}d[e{f"),
    ("closing bracket in flow mapping", "{a: b]}"),
    ("long", "a: " + "x" * 2000),
    ("spaces before a comment", "a: b  # c\nd: e"),
    ("less indented continuation ends it", "a:\n  b\n c"),
    ("continuation at the key's column", "a: b\nc"),
    ("continuation of a sequence entry", "- a\n  b\n- c"),
    ("sequence entry continuation at the dash", "- a\n- b\nc"),
    # line breaks across lines: LS and PS kept, NEL folded
    ("ls between words", "a: b\u2028c"),
    ("ps then a space", "a: b\u2029 c"),
    ("nel between words", "a: b\x85c"),
    ("ls then an empty ps line", "x\u2028\u2029y"),
    ("ps after an empty line", "x\n\u2029\ny"),
    # a separator on a following line ends it (scan_plain_spaces gives None)
    ("separator after an ls", "x\u2028---\ny"),
    ("document end then text", "a\n... b"),
    ("separator in flow", "[a\n---\n]"),
    ("separator after a value", "a: b\n---"),
    ("separator after empty lines", "a: b\n\n\n...\n"),
    # a colon before a flow indicator, outside and inside flow
    ("colon comma in block", "a:, b"),
    ("colon bracket in block", "a:[b]"),
    ("colon brace in block", "a:{b}"),
    ("colon comma in flow", "[a:, b]"),
    ("colon bracket in flow mapping", "{a:[b]}"),
    ("colon brace in flow mapping", "{a:}"),
    ("hash after a colon", "a:#b"),
]

STRUCTURE: list[Case] = [
    ("block entry after a quoted scalar", "'a' - b"),
    ("key indicator after a quoted scalar", "'a' ? b"),
    ("value after a value", "a: b: c"),
    ("sequence then a less indented entry", "- a\n  - b\n - c"),
    ("sequence then a key", "a:\n  - b\n  - c\n d: e"),
    ("sequence entry then a key", "- a\n  b: c"),
    ("four block ends at once", "a:\n  b:\n    c:\n      d\ne: f"),
    ("flow over lines in a mapping", "a: [b,\nc]"),
    ("flow end on the next line", "a: [b\n]"),
    ("flow under a key", "a:\n  [b,\n c]"),
    ("flow nested", "[a, {b: c}]"),
    ("flow mapping of collections", "{a: [b, c], d: {e: f}}"),
    ("flow sequence over a break", "[\n]"),
    ("flow mapping over a break", "{\n}"),
    ("stray sequence end", "]"),
    ("stray mapping end", "}"),
    ("sequence closed twice", "[a]]"),
    ("mapping closed twice", "{a: b}}"),
    ("two commas", "[a,,]"),
    ("lone comma", ","),
    ("comma in block", "a, b"),
    ("flow sequence key in a sequence", "- [a, b]: c"),
    ("two explicit keys", "? a\n? b"),
    ("explicit sequence key", "? - a\n  - b\n: c"),
    ("explicit empty key", "?\n: b"),
    ("explicit empty key and value", "? \n: "),
    ("empty sequence entries", "- \n- "),
    ("empty sequence entries without spaces", "-\n-"),
    ("compact nested sequences", "- - - a"),
    ("indentless sequence", "a:\n- b\n- c\nd: e"),
    ("empty entry in a nested sequence", "a:\n  - b\n  -\n  - c"),
    ("two documents with text", "--- a\n--- b\n..."),
    ("empty documents", "---\n...\n---\n..."),
    ("document end then text", "... a"),
    ("document start before a literal", "--- |\n  x"),
    ("document start before a folded scalar", "--- >\n x"),
    ("document end after a plain scalar", "a\n..."),
    ("document start after a sequence", "- a\n---\n- b"),
    ("indented mapping", "  a: 1\n  b: 2"),
    ("indented then less indented", "  a: 1\nb: 2"),
    ("flow unclosed over a break", "a: [b, c\n"),
    ("flow in a sequence entry", "- [a,\n  b]\n- c"),
    ("comment between entries", "- a\n# c\n- b"),
    ("comment at the end without a break", "a: b # c"),
    ("comment only lines", "# a\n  # b\n"),
    ("value indicator in flow after a quoted key", "{'a':b}"),
    ("value indicator in flow after a plain key", "{a :b}"),
    ("block mapping in a flow is plain", "[a: b: c]"),
    ("sequence entry in flow", "[- a]"),
    ("explicit key in flow", "{? a: b}"),
    ("deep indentation", "".join("  " * level + f"k{level}:\n" for level in range(30)) + "x: y"),
]

# A `]` or `}` outside a flow collection takes `flow_level` below 0, and PyYAML keeps going: the
# tokens after it are read as in a flow collection (`if self.flow_level:` is true), simple keys are
# kept by the negative level, and a `[` brings it back to 0, the block context.
STRAY_FLOW_ENDS: list[Case] = [
    ("block sequence after a stray end", "]\n- a\n- b"),
    ("nested mapping after a stray end", "}\na: b\n  c: d"),
    ("a bracket back to the block context", "] [\n- a"),
    ("two stray ends then a flow key", "]]\n[a]: b"),
    ("key indicator after a stray end", "] ? a"),
    ("literal after a stray end", "]\n|\n x"),
    ("a mapping over lines after a stray end", "] a: b\n c"),
    ("a quoted separator after a stray end", "]\n'a\n---\nb'"),
    ("flow indicators in a plain scalar after a stray end", "] a, b ? c"),
    ("block entry after a stray end", "] - a"),
    ("document start after a stray end", "]\n---\na: b"),
    ("stray end between keys", "a: 1\n]\nb: 2"),
    ("flow mapping key after a stray end", "}\n{a: b}: c"),
    ("two levels down and two up", "]] [["),
    ("anchor and alias keys after a stray end", "] &x k: *x"),
    ("directive after a stray end", "]\n%YAML 1.1\n---"),
    ("two values after a stray end", "] a: b: c"),
    ("key on two lines after a stray end", "] a\n: b"),
    ("long key after a stray end", "] " + "k" * 1025 + ": v"),
    ("stray end in a block sequence", "- a\n- ]\n- b"),
]

# Python's look-ahead: tokens wait while a simple key may still come, so an error can come before
# tokens already scanned. The cases are driven token by token as `yaml.scan` drives the scanner.
LOOK_AHEAD: list[Case] = [
    ("required key stale past 1024 in a flow", "a: 1\nb [" + "x, " * 400 + "y]"),
    ("required key stale at a break in a flow", "a: 1\nb [x,\ny]"),
    ("required key stale in a nested flow", "a: 1\nb {x: [y,\nz]}"),
    ("required nested key stale past 1024 in a flow", "a:\n  b: 1\n  c [" + "x, " * 400 + "]"),
    ("key not required stale past 1024 in a flow", "- a\n- b [" + "x, " * 400 + "y]: c"),
    ("flow key resolved at 1024", "[" + "abcdefgh, " * 102 + "yz]: v"),
    ("flow key stale at 1025", "[" + "abcdefgh, " * 102 + "yzw]: v"),
    ("block ends then a required key at the end", "a:\n  b:\n    c: d\ne"),
    ("block ends then a key", "a:\n  b:\n    c: d\ne: f"),
    ("block ends then a sequence", "a:\n  b:\n    - c\n- d"),
    ("block ends then an error", "a:\n  b:\n    c: d\n'e' - f"),
    ("anchor then a stale key", "a: 1\n&x b\nc: d"),
    ("tag then a key", "a: 1\n!t b: c"),
    ("quoted key then an unclosed flow", "'a': [b, 'c"),
    ("plain key then a bad escape", 'a: "\\q"'),
    ("flow key then a bad anchor", "[a, b]: &"),
    ("key with a flow sequence then a tab", "[a, b]\t: c"),
]

READER_ERRORS: list[Case] = [
    *(
        (f"raw U+{code:04X}", f"a: {chr(code)}")
        for code in [0x00, 0x08, 0x0B, 0x0C, 0x1F, 0x7F, 0x80, 0x84, 0x86, 0x9F, 0xFFFE, 0xFFFF]
    ),
    ("control at the very start", "\x01"),
    ("control after a long line", "a: 1\n" + "b" * 1000 + "\x01"),
    ("control after a bom", "\ufeff\x00"),
    ("control in single quotes", "'\x01'"),
    ("control after an unclosed flow", "[\n\x02"),
    ("two controls", "a\x01\x02"),
    ("control after a directive", "%YAML 1.1\x03\n---"),
    ("allowed edges in a plain scalar", "a: \xa0\ud7ff\ue000\ufffd\U00010000\U0010ffff\U0001fffe"),
    ("allowed nel in single quotes", "a: '\x85'"),
]

# Exceptions that are not a `YAMLError`: Python's `ValueError`, which escapes `_load`.
ESCAPES: list[Case] = [
    ("escape past unicode", '"\\U00110000"'),
    ("escape of ffffffff", '"\\UFFFFFFFF"'),
    ("escape past unicode on line 2", 'a: 1\nb: "x\\U7FFFFFFF"'),
    ("yaml major of 4301 digits", "%YAML " + "1" * 4301 + ".1\n---"),
    ("yaml major of 4301 digits with leading zeros", "%YAML " + "0" * 4300 + "1.1\n---"),
    ("yaml minor of 5000 digits", "%YAML 1." + "1" * 5000 + "\n---"),
    ("yaml major of 5000 digits before a bad minor", "%YAML " + "9" * 5000 + ".x"),
    ("yaml of 4301 digits on line 3", "a: 1\n...\n%YAML " + "1" * 4301 + ".1\n---"),
    ("yaml major of 4301 zeros", "%YAML " + "0" * 4301 + ".1\n---"),
    ("yaml minor of 4301 zeros", "%YAML 1." + "0" * 4301 + "\n---"),
]

# ---------------------------------------------------------------- the reader's walks

READER_TEXTS: list[str] = [
    "",
    "a\rb\r\nc\x85d\u2028e\u2029f\ng",
    "\r",
    "a\r",
    "\r\r\n\n\r",
    "\n\r",
    "\r\x85",
    "\x85\x85\u2028\u2029",
    "\ufeffa\ufeffb\n\ufeff\ufeff",
    "\u00e9\U0001f600x\r\ny",
    "\t \xa0\u200b\U0010ffff\ufffd",
    "a: 1\nb: [2,\u2028 3]",
]

# ---------------------------------------------------------------- recording

# The golden must stay under the repository's 1 MB file hook.
MAX_BYTES = 1000 * 1024

# `record_pyyaml.py`'s texts longer than this are left out, to stay under the hook: its large
# document, its 1024-character keys and its numbers of thousands of digits. The scanner's corpus
# has long keys, long plain scalars and long numbers of its own.
LONGEST = 600

# Of `record_pyyaml.py`'s random flow collections, only the first seeds: to a scanner they repeat.
MOST: dict[str, int] = {"fuzz": 100}


def _task2() -> ModuleType:
    """`record_pyyaml.py`, read without writing its bytecode."""
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("record_pyyaml", TASK2)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _short(text: str) -> str:
    shown = repr(text[:40])
    return shown if len(text) <= 40 else shown + "..."


def libyaml_corpus() -> dict[str, list[Case]]:
    """`record_pyyaml.py`'s corpus: each public upper-case list of `(name, text)` cases, and each
    of texts (each text a document, named by its place), as a section of the list's name in lower
    case, without its texts longer than `LONGEST`, and cut to `MOST`. Its private lists feed its
    public ones."""
    task2 = _task2()
    sections: dict[str, list[Case]] = {}
    for name, value in vars(task2).items():
        if not name.isupper() or name.startswith("_") or not isinstance(value, list):
            continue
        items: list[object] = value
        cases: list[Case]
        if all(
            isinstance(item, tuple) and len(item) == 2 and all(isinstance(p, str) for p in item)
            for item in items
        ):
            cases = [(str(item[0]), str(item[1])) for item in value]
        elif all(isinstance(item, str) for item in items):
            cases = [(f"#{index} {_short(text)}", text) for index, text in enumerate(value)]
        else:
            continue
        kept = [(case, text) for case, text in cases if len(text) <= LONGEST]
        if kept:
            sections[name.lower()] = kept[: MOST.get(name.lower())]
    assert {"implicit", "styles", "control", "line_breaks", "documents"} <= set(sections), sorted(
        sections
    )
    return sections


def scanner_corpus() -> dict[str, list[Case]]:
    return {
        "simple_keys": SIMPLE_KEYS,
        "tabs": TABS,
        "block_scalars": BLOCK_SCALARS,
        "quoted": QUOTED,
        "tags_and_uris": TAGS_AND_URIS,
        "directives": DIRECTIVES,
        "byte_order_marks": BYTE_ORDER_MARKS,
        "line_breaks": LINE_BREAKS,
        "found_characters": FOUND_CHARACTERS,
        "plain_scalars": PLAIN_SCALARS,
        "structure": STRUCTURE,
        "stray_flow_ends": STRAY_FLOW_ENDS,
        "look_ahead": LOOK_AHEAD,
        "reader_errors": READER_ERRORS,
        "escapes": ESCAPES,
    }


def _lone(text: str) -> bool:
    return any(0xD800 <= ord(char) <= 0xDFFF for char in text)


def _text(text: str) -> str:
    """The text, each lone surrogate as U+FFFD (ruling: a Rust `String` holds none)."""
    return "".join("\ufffd" if 0xD800 <= ord(char) <= 0xDFFF else char for char in text)


def _mark(mark: yaml.Mark) -> list[int]:
    return [mark.index, mark.line, mark.column]


def _token(token: yaml.Token) -> list[object]:
    """`[id, start index, line, column, end index, line, column, fields...]`."""
    recorded: list[object] = [
        type(token).id,  # type: ignore[attr-defined]
        *_mark(token.start_mark),
        *_mark(token.end_mark),
    ]
    if isinstance(token, yaml.DirectiveToken):
        value = token.value
        directive: object = None
        if value is not None and token.name == "YAML":
            major, minor = value
            assert isinstance(major, int)
            assert isinstance(minor, int)
            directive = {"version": [str(major), str(minor)]}
        elif value is not None:
            handle, prefix = value
            assert isinstance(handle, str)
            assert isinstance(prefix, str)
            directive = {"tag": [handle, prefix]}
        recorded += [token.name, directive]
    elif isinstance(token, yaml.AliasToken | yaml.AnchorToken):
        recorded.append(token.value)
    elif isinstance(token, yaml.TagToken):
        handle, suffix = token.value
        recorded += [handle, suffix]
    elif isinstance(token, yaml.ScalarToken):
        assert token.plain == (token.style is None)
        recorded += [_text(token.value), token.plain, token.style]
    return recorded


def _ids() -> dict[str, str]:
    """Each token class's `id`, by its kind."""
    classes = [
        value
        for value in vars(yaml.tokens).values()
        if isinstance(value, type)
        and issubclass(value, yaml.tokens.Token)
        and value is not yaml.tokens.Token
    ]
    assert len(classes) == 20, classes
    return {cls.__name__.removesuffix("Token"): cls.id for cls in classes}  # type: ignore[attr-defined]


def _scan(text: str) -> tuple[list[yaml.Token], BaseException | None, int | None]:
    """`yaml.scan`, written out: the tokens yielded, the exception, and the reader's line when an
    exception that is not a `YAMLError` escaped."""
    try:
        loader = yaml.SafeLoader(text)
    except yaml.reader.ReaderError as error:
        return [], error, None
    tokens: list[yaml.Token] = []
    try:
        while loader.check_token():
            tokens.append(loader.get_token())  # type: ignore[no-untyped-call]
    except Exception as error:
        line = None if isinstance(error, yaml.YAMLError) else loader.line
        return tokens, error, line
    finally:
        loader.dispose()
    return tokens, None, None


def _listed(text: str) -> tuple[list[yaml.Token], BaseException | None]:
    try:
        return list(yaml.scan(text, Loader=yaml.SafeLoader)), None
    except Exception as error:
        return [], error


def _mark_of(error: BaseException, name: str) -> list[int] | None:
    mark = getattr(error, name, None)
    return None if mark is None else _mark(mark)


def _error(error: BaseException, line: int | None) -> dict[str, object]:
    yaml_error = isinstance(error, yaml.YAMLError)
    if not yaml_error:
        # Only `int()` and `chr()` raise inside the scanner, and only `ValueError`.
        assert isinstance(error, ValueError), error
        assert line is not None
    return {
        "class": type(error).__name__,
        "yaml_error": yaml_error,
        "str": None if yaml_error else str(error),
        "problem": getattr(error, "problem", None),
        "problem_mark": _mark_of(error, "problem_mark"),
        "context": getattr(error, "context", None),
        "context_mark": _mark_of(error, "context_mark"),
        "line": None if yaml_error else line,
    }


def record_scan(name: str, text: str) -> dict[str, object]:
    assert not _lone(text), name
    tokens, error, line = _scan(text)
    listed, listed_error = _listed(text)
    if error is None:
        assert listed_error is None, (name, listed_error)
        assert [_token(token) for token in listed] == [_token(token) for token in tokens], name
    else:
        assert listed_error is not None, name
        assert type(listed_error) is type(error), name
        assert str(listed_error) == str(error), name
    return {
        "name": name,
        "text": text,
        "tokens": [_token(token) for token in tokens],
        "error": None if error is None else _error(error, line),
        "lone_surrogates": any(
            isinstance(token, yaml.ScalarToken) and _lone(token.value) for token in tokens
        ),
    }


def record_reader(text: str) -> dict[str, object]:
    reader = yaml.reader.Reader(text)
    marks: list[list[int]] = []
    for step in range(len(text) + 1):
        marks.append(_mark(reader.get_mark()))
        if step < len(text):
            reader.forward()
    fresh = yaml.reader.Reader(text)
    prefixes = [fresh.prefix(length) for length in range(len(text) + 3)]
    return {"text": text, "marks": marks, "prefixes": prefixes}


def _section(cases: list[Case]) -> list[dict[str, object]]:
    names = [name for name, _ in cases]
    assert len(names) == len(set(names)), [name for name in names if names.count(name) > 1]
    return [record_scan(name, text) for name, text in cases]


def _check(scanner: dict[str, list[dict[str, Any]]]) -> None:
    """What the scanner's sections are for holds of what Python did."""

    def errors(section: str) -> list[dict[str, Any]]:
        return [case["error"] for case in scanner[section] if case["error"] is not None]

    assert all(not error["yaml_error"] for error in errors("escapes"))
    assert len(errors("escapes")) == len(ESCAPES)
    assert all(error["class"] == "ReaderError" for error in errors("reader_errors"))
    assert len(errors("reader_errors")) == len(READER_ERRORS) - 2
    for section, cases in scanner.items():
        if section != "escapes":
            assert all(case["error"] is None or case["error"]["yaml_error"] for case in cases), (
                section
            )
    surrogates = [case["name"] for case in scanner["quoted"] if case["lone_surrogates"]]
    assert len(surrogates) == 4, surrogates


def _escaped(char: str) -> str:
    """A character as a JSON escape, past U+FFFF as a surrogate pair."""
    code = ord(char)
    if code <= 0xFFFF:
        return f"\\u{code:04x}"
    code -= 0x10000
    return f"\\u{0xD800 + (code >> 10):04x}\\u{0xDC00 + (code & 0x3FF):04x}"


def _dump(golden: dict[str, Any]) -> str:
    """The golden as JSON, one case per line: small diffs, and under the 1 MB hook. Printable
    characters past ASCII are written as they are, the others escaped."""

    def line(item: object) -> str:
        return "".join(
            char if char.isprintable() else _escaped(char)
            for char in json.dumps(item, separators=(",", ":"), ensure_ascii=False)
        )

    def block(items: list[Any]) -> str:
        return "[\n" + ",\n".join(line(item) for item in items) + "\n]"

    def sections(corpus: dict[str, list[Any]]) -> str:
        return (
            "{\n"
            + ",\n".join(f"{json.dumps(name)}: {block(cases)}" for name, cases in corpus.items())
            + "\n}"
        )

    parts = [
        f'"versions": {line(golden["versions"])}',
        f'"ids": {line(golden["ids"])}',
        f'"libyaml_corpus": {sections(golden["libyaml_corpus"])}',
        f'"scanner_corpus": {sections(golden["scanner_corpus"])}',
        f'"reader": {block(golden["reader"])}',
    ]
    return "{\n" + ",\n".join(parts) + "\n}\n"


def main() -> None:
    assert yaml.__version__ == "6.0.3", yaml.__version__
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    scanner = {section: _section(cases) for section, cases in scanner_corpus().items()}
    _check(scanner)
    golden: dict[str, Any] = {
        "versions": {
            "pyyaml": yaml.__version__,
            "python": ".".join(str(part) for part in sys.version_info[:3]),
        },
        "ids": _ids(),
        "libyaml_corpus": {section: _section(cases) for section, cases in libyaml_corpus().items()},
        "scanner_corpus": scanner,
        "reader": [record_reader(text) for text in READER_TEXTS],
    }
    dumped = _dump(golden)
    assert json.loads(dumped) == golden
    size = len(dumped.encode("utf-8"))
    assert size < MAX_BYTES, f"the golden is {size} bytes"
    OUTPUT.write_text(dumped, encoding="utf-8")


if __name__ == "__main__":
    main()
