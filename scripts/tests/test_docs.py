"""The repository's documentation describes the Rust api: its links resolve, the `just` recipes it
names exist, and it names neither the Python api nor an api docs page at `/docs`.

The files checked are the maintained docs (`DOCS`). `docs/superpowers/**` is left alone: its plans
and specs are history, and name what was true when they were written. A link from a checked file
into that folder is still checked, since the link is the checked file's.

Each test runs once per file, so a failure names the file, and its message lists every hit as
`file:line`.

Plan: milestone 5, Task 11 ("The docs describe the Rust api").
"""

import fnmatch
import re
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import unquote

import pytest

REPO = Path(__file__).resolve().parents[2]

MARKDOWN = (
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "docs/architecture.md",
    "docs/development.md",
    "docs/configuration.md",
    "docs/roadmap.md",
    "docs/hardware.md",
    ".github/README.md",
    "services/api/README.md",
    "packages/contracts/README.md",
)
# Not Markdown: its `just` recipes are read from its inline code, and it has no links.
ENV_EXAMPLE = ".env.example"
DOCS = (*MARKDOWN, ENV_EXAMPLE)

# What only the Python api had. Matched anywhere in a line, code included, ignoring case.
PYTHON_API = (
    "src/vt_api",
    "vt_api.",
    "vt_contracts.",
    "python -m vt_api",
    "vt-api-openapi",
    "import-linter",
    "lint-imports",
    "alembic",
    "sqlcipher3",
    "uvicorn --factory vt_api",
    "voice_check.py",
)


@dataclass(frozen=True)
class Line:
    """One line of a doc, numbered from 1, and whether it sits in a code block."""

    number: int
    text: str
    code: bool


def lines(relative: str) -> list[Line]:
    """The file's lines, each marked as code when it is in a fenced or indented code block.

    Fences: up to three spaces, then three or more backticks or tildes; the block ends at a fence of
    the same character, at least as long, with nothing after it. An indented block: lines indented
    by four spaces or a tab after a blank line, where the last text before that blank line is not a
    list item or its continuation (those indent their paragraphs too).
    """
    text = (REPO / relative).read_text(encoding="utf-8")
    if relative == ENV_EXAMPLE:
        return [Line(n, t, code=False) for n, t in enumerate(text.splitlines(), start=1)]
    result: list[Line] = []
    fence: str | None = None
    indented = False
    previous_blank = True
    last_text = ""
    for number, line in enumerate(text.splitlines(), start=1):
        if fence is not None:
            result.append(Line(number, line, code=True))
            closing = re.match(r"^ {0,3}(`{3,}|~{3,})\s*$", line)
            if closing and closing[1][0] == fence[0] and len(closing[1]) >= len(fence):
                fence = None
            continue
        opening = re.match(r"^ {0,3}(`{3,}|~{3,})", line)
        if opening:
            fence = opening[1]
            indented = False
            result.append(Line(number, line, code=True))
            previous_blank = False
            continue
        blank = not line.strip()
        is_indented = line.startswith(("    ", "\t"))
        if indented and (blank or is_indented):
            result.append(Line(number, line, code=not blank))
        elif is_indented and previous_blank and not _in_list(last_text):
            indented = True
            result.append(Line(number, line, code=True))
        else:
            indented = False
            result.append(Line(number, line, code=False))
            if not blank:
                last_text = line
        previous_blank = blank
    return result


def _in_list(line: str) -> bool:
    """Whether a line is a list item, or indented as one's continuation."""
    return bool(re.match(r"^\s*([-*+]|\d+[.)])\s", line)) or line.startswith((" ", "\t"))


def code_spans(text: str) -> Iterator[str]:
    """The contents of the line's inline code spans (a run of backticks to the next run as long)."""
    for match in re.finditer(r"(`+)(.+?)(?<!`)\1(?!`)", text):
        yield match[2].strip()


def without_code_spans(text: str) -> str:
    return re.sub(r"(`+)(.+?)(?<!`)\1(?!`)", "", text)


# ------------------------------------------------------------------------------- links and anchors


def github_slug(heading: str) -> str:
    """A heading's anchor as GitHub writes it, before duplicates are numbered.

    Its rendered text (links keep their text; code backticks, `*` and the `_` that mark emphasis go,
    the `_` inside a word stays), lowercased; every character that is not a letter, digit, space,
    `-` or `_` dropped; each space a `-`.
    """
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading)
    text = re.sub(r"<[^>]+>", "", text)
    text = text.replace("`", "").replace("*", "")
    text = re.sub(r"(?<!\w)_+|_+(?!\w)", "", text)
    text = re.sub(r"[^\w\- ]", "", text.strip().lower())
    return text.replace(" ", "-")


def anchors(relative: str) -> set[str]:
    """Every heading anchor of a Markdown file: the second `Setup` is `setup-1`, and so on."""
    seen: dict[str, int] = {}
    result: set[str] = set()
    for line in lines(relative):
        if line.code:
            continue
        heading = re.match(r"^ {0,3}#{1,6}\s+(.*?)(?:\s+#+)?\s*$", line.text)
        if heading is None:
            continue
        slug = github_slug(heading[1])
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        result.add(slug if count == 0 else f"{slug}-{count}")
    return result


INLINE_LINK = re.compile(r"!?\[(?:[^\[\]]|\[[^\]]*\])*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
REFERENCE = re.compile(r"^ {0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s|$)")
HTML_LINK = re.compile(r"\b(?:href|src)=\"([^\"]+)\"")
SCHEME = re.compile(r"^[a-zA-Z][a-zA-Z0-9+.-]*:")


def link_targets(relative: str) -> Iterator[tuple[int, str]]:
    """Every link and image target outside code: inline, reference definitions and HTML."""
    for line in lines(relative):
        if line.code:
            continue
        text = without_code_spans(line.text)
        for pattern in (INLINE_LINK, REFERENCE, HTML_LINK):
            for match in pattern.finditer(text):
                yield line.number, match[1]


def broken_link(relative: str, target: str) -> str | None:
    """Why a relative target does not resolve, or None when it does (or is not relative)."""
    if SCHEME.match(target):  # http(s), mailto, and any other scheme: not a file here
        return None
    path_part, _, anchor = target.partition("#")
    path_part = unquote(path_part.partition("?")[0])
    if not path_part:
        destination = relative
    else:
        base = REPO if path_part.startswith("/") else (REPO / relative).parent
        resolved = (base / path_part.lstrip("/")).resolve()
        if not resolved.exists():
            return "no such file or folder"
        if not resolved.is_relative_to(REPO):
            return "outside the repository"
        destination = resolved.relative_to(REPO).as_posix()
    if not anchor or not destination.endswith(".md") or (REPO / destination).is_dir():
        return None  # line anchors of source files and folder anchors are GitHub's, not headings
    if unquote(anchor).lower() not in anchors(destination):
        return f"no heading with the anchor #{anchor} in {destination}"
    return None


@pytest.mark.parametrize("doc", MARKDOWN)
def test_every_relative_link_resolves(doc: str) -> None:
    """A relative link or image names a file or folder that exists; its `#anchor` a heading there.

    Links in fenced and indented code blocks and in inline code are not links. Targets with a scheme
    (`https:`, `mailto:` …) are not checked. A target starting with `/` is read from the repository
    root, as GitHub does. An anchor is checked only on a Markdown file (`file.md#a`, or `#a` on the
    doc itself), against its headings' GitHub anchors.
    """
    broken = [
        f"{doc}:{number}: ({target}) {why}"
        for number, target in link_targets(doc)
        if (why := broken_link(doc, target)) is not None
    ]
    assert not broken, "broken links:\n" + "\n".join(broken)


# --------------------------------------------------------------------------------- just recipes


def justfile_recipes() -> set[str]:
    """The justfile's recipe names, private ones and aliases included.

    A recipe line: an optional `@`, the name, its parameters, then `:` not followed by `=` (that
    is an assignment). Quoted default values are blanked first, so a `:` inside one does not count.
    """
    recipes: set[str] = set()
    for line in (REPO / "justfile").read_text(encoding="utf-8").splitlines():
        alias = re.match(r"^alias\s+([A-Za-z_][\w-]*)\s*:=", line)
        if alias:
            recipes.add(alias[1])
            continue
        unquoted = re.sub(r"\"[^\"]*\"|'[^']*'", '""', line)
        recipe = re.match(r"^@?([A-Za-z_][\w-]*)(?:\s[^:]*)?:(?!=)", unquoted)
        if recipe and recipe[1] not in {"set", "export", "import", "mod"}:
            recipes.add(recipe[1])
    return recipes


# `just` as the command: at the start of the snippet, after a `$ ` prompt, or after `;`, `&&`,
# `||`, `|` or `(`. Its first argument, when it is a name (or a glob such as `check-*`), is the
# recipe; `just --list` and `just <recipe>` name none.
JUST = re.compile(r"(?:^|[;&|(])\s*(?:\$\s+)?just\s+([A-Za-z_*][\w*-]*)")


def recipes_named(relative: str) -> Iterator[tuple[int, str]]:
    """Every recipe a `just` command names in inline code or in a code block."""
    for line in lines(relative):
        snippets = [line.text] if line.code else list(code_spans(line.text))
        for snippet in snippets:
            for match in JUST.finditer(snippet):
                yield line.number, match[1]


@pytest.mark.parametrize("doc", DOCS)
def test_every_just_recipe_named_exists(doc: str) -> None:
    """Every `just <recipe>` in inline code or a code block is a recipe of the justfile.

    Its arguments are ignored. A glob (`just check-*`) must match at least one recipe.
    """
    recipes = justfile_recipes()
    missing = [
        f"{doc}:{number}: just {name}"
        for number, name in recipes_named(doc)
        if not fnmatch.filter(recipes, name)
    ]
    assert not missing, "recipes the justfile does not have:\n" + "\n".join(missing)


# ------------------------------------------------------------------------- what the Rust api is


@pytest.mark.parametrize("doc", DOCS)
def test_no_doc_names_the_python_api(doc: str) -> None:
    """None of `PYTHON_API` appears in the doc, ignoring case, in prose or code alike."""
    hits = [
        f"{doc}:{line.number}: {pattern}"
        for line in lines(doc)
        for pattern in PYTHON_API
        if pattern in line.text.lower()
    ]
    assert not hits, "the Python api named:\n" + "\n".join(hits)


# The api labelled with its old framework, as the README's diagram did: "api (FastAPI)". `pron` is
# still FastAPI, and Kokoro-FastAPI is a TTS server: neither is written this way.
API_IS_FASTAPI = re.compile(r"\bapi\s*\(\s*FastAPI\b", re.IGNORECASE)


@pytest.mark.parametrize("doc", DOCS)
def test_no_doc_labels_the_api_fastapi(doc: str) -> None:
    """No line labels the api as FastAPI (`api (FastAPI…`), in prose, tables or diagrams."""
    hits = [
        f"{doc}:{line.number}: {line.text.strip()}"
        for line in lines(doc)
        if API_IS_FASTAPI.search(line.text)
    ]
    assert not hits, "the api labelled FastAPI:\n" + "\n".join(hits)


# A `/docs` that is a route: not followed by a letter, digit, `_`, `-`, or a `.` or `/` that goes
# on with one (`docs.astral.sh`, `/docs/architecture.md`), and not preceded by `/` (a host:
# `https://docs.…`) or `.` (`../docs`, a relative path to the repository's folder).
DOCS_ROUTE = re.compile(r"(?<![/.])/docs(?![\w-]|[./]\w)")
URL = re.compile(r"[a-zA-Z][a-zA-Z0-9+.-]*://[^\s)>\"'`]+")


def docs_routes(text: str) -> Iterator[str]:
    """The `/docs` routes a line names, each with what precedes it on the line, for the message.

    A URL to the repository on GitHub (`https://github.com/…/tree/master/docs`) names the folder,
    not a route: those are left out.
    """
    github = [m.span() for m in URL.finditer(text) if "github.com/" in m[0]]
    for match in DOCS_ROUTE.finditer(text):
        if any(start <= match.start() < end for start, end in github):
            continue
        yield text[max(0, match.start() - 40) : match.end()].strip()


@pytest.mark.parametrize("doc", DOCS)
def test_no_doc_promises_api_docs_at_docs(doc: str) -> None:
    """No doc names a `/docs` route ("API docs at `/docs`", `http://localhost:8080/docs`).

    The Rust api serves `/openapi.json` and no docs page. The repository's `docs/` folder is not a
    route: `docs/architecture.md`, `../docs/development.md`, `../docs`, and GitHub URLs into it.
    """
    hits = [
        f"{doc}:{line.number}: …{context}"
        for line in lines(doc)
        for context in docs_routes(line.text)
    ]
    assert not hits, "a /docs route named:\n" + "\n".join(hits)
