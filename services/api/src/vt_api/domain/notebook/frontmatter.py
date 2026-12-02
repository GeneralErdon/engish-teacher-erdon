"""YAML front matter: `---\\n<yaml>---\\n<body>`. The body is everything after the closing line and
is kept byte for byte. YAML is only ever read with `safe_load` and written with `safe_dump`, so
model text is always a value, never YAML of its own."""

from collections.abc import Mapping

import yaml

_FENCE = "---"
_FastSafeLoader = getattr(yaml, "CSafeLoader", yaml.SafeLoader)


def _safe_load(text: str) -> object:
    """`safe_load`, through libyaml when present: about ten times faster, and every
    conversation's start reads every session note. libyaml refuses a few characters PyYAML
    accepts, so a refusal is read again by PyYAML, which also reports the line."""
    try:
        return yaml.load(text, Loader=_FastSafeLoader)  # noqa: S506 (a safe loader)
    except yaml.YAMLError:
        return yaml.safe_load(text)


class FrontMatterError(ValueError):
    """The front matter is not a YAML mapping. `line` is the file's line (1-based), if known."""

    def __init__(self, message: str, line: int | None = None) -> None:
        super().__init__(message if line is None else f"Line {line}: {message}")
        self.message = message
        self.line = line


def _parts(text: str) -> tuple[str, str] | None:
    """The YAML and the body, or `None` when the text has no front matter."""
    lines = text.splitlines(keepends=True)
    if not lines or lines[0].rstrip("\r\n") != _FENCE:
        return None
    for index, line in enumerate(lines[1:], start=1):
        if line.rstrip("\r\n") == _FENCE:
            return "".join(lines[1:index]), "".join(lines[index + 1 :])
    return None


def split_front_matter(text: str) -> tuple[dict[str, object], str]:
    """The mapping and the body. Text with no front matter is all body."""
    parts = _parts(text)
    if parts is None:
        return {}, text
    source, body = parts
    return _load(source), body


def _load(source: str) -> dict[str, object]:
    try:
        loaded = _safe_load(source)
    except yaml.YAMLError as error:
        mark = getattr(error, "problem_mark", None) or getattr(error, "context_mark", None)
        problem = getattr(error, "problem", None) or "the YAML could not be read"
        # +1 for 1-based lines, +1 for the opening `---`.
        raise FrontMatterError(str(problem), mark.line + 2 if mark else None) from None
    if loaded is None:
        return {}
    if not isinstance(loaded, dict):
        msg = "The front matter must be a list of `key: value` lines."
        raise FrontMatterError(msg, 2)
    return {str(key): value for key, value in loaded.items()}


class _PlainDumper(yaml.SafeDumper):
    """`safe_dump` without anchors and aliases: two values that happen to be one object (the
    same date) must not become `&id001`/`*id001`, which breaks if the learner deletes the
    first."""

    def ignore_aliases(self, data: object) -> bool:
        return True


def _dump(meta: Mapping[str, object]) -> str:
    if not meta:
        return ""
    return yaml.dump(dict(meta), Dumper=_PlainDumper, sort_keys=False, allow_unicode=True)


def join_front_matter(meta: Mapping[str, object], body: str) -> str:
    return f"{_FENCE}\n{_dump(meta)}{_FENCE}\n{body}"


def _is_key_line(line: str) -> bool:
    """A top-level `key:` line. Indented lines, comments, blank lines and `- ` items (which
    PyYAML writes at the key's own indentation) continue the key above."""
    return bool(line.strip()) and line[0] not in " \t#-"


def _blocks(source: str) -> list[tuple[str | None, str, str]] | None:
    """`source` cut into (key, its lines, trailing comments and blank lines), the first block
    being what comes before any key. `None` when the cut cannot be trusted."""
    blocks: list[list[str]] = [[]]
    for line in source.splitlines(keepends=True):
        if _is_key_line(line):
            blocks.append([])
        blocks[-1].append(line)
    cut: list[tuple[str | None, str, str]] = [(None, "".join(blocks[0]), "")]
    for lines in blocks[1:]:
        tail = len(lines)
        while tail > 1 and (not lines[tail - 1].strip() or lines[tail - 1].startswith("#")):
            tail -= 1
        core = "".join(lines[:tail])
        try:
            loaded = _safe_load(core)
        except yaml.YAMLError:
            return None
        if not isinstance(loaded, dict) or len(loaded) != 1:
            return None
        cut.append((str(next(iter(loaded))), core, "".join(lines[tail:])))
    return cut


def set_keys(text: str, updates: Mapping[str, object]) -> str:
    """`text` with only these keys changed (new ones at the end). Every other line, comments
    included, stays exactly as written, so the learner's own keys are never rewritten.
    Raises `FrontMatterError` when the front matter is broken."""
    parts = _parts(text)
    if parts is None:
        return join_front_matter(updates, text)
    source, body = parts
    meta = _load(source)
    blocks = _blocks(source)
    keys = [key for key, _, _ in blocks or [] if key is not None]
    if blocks is None or sorted(keys) != sorted(meta) or len(set(keys)) != len(keys):
        # A layout the cut does not understand: rewrite it whole rather than guess.
        return join_front_matter({**meta, **updates}, body)
    written: list[str] = []
    for key, core, tail in blocks:
        if key is not None and key in updates:
            written.append(_dump({key: updates[key]}) + tail)
        else:
            written.append(core + tail)
    added = {key: value for key, value in updates.items() if key not in meta}
    new_source = "".join(written)
    if new_source and not new_source.endswith("\n"):
        new_source += "\n"
    return f"{_FENCE}\n{new_source}{_dump(added)}{_FENCE}\n{body}"
