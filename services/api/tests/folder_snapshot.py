"""Everything in a learning folder, as JSON on stdout, for the end-to-end flows
(`apps/desktop/e2e/learning-folder.spec.ts`), which have no YAML reader of their own:

    uv run python services/api/tests/folder_snapshot.py <folder>

The answer maps each file's path, relative and with `/`, to `{"text": ...}`, plus:
- for a Markdown file, `"meta"` (its front matter, read with `yaml.safe_load`; `null` when it
  has none or it is not a mapping) and `"body"` (everything after the closing `---`);
- for a JSON file, `"json"` (`null` when it does not parse).

Dates and times in front matter come out as ISO strings. Files whose name starts with a dot are
left out: the api's temporary files, which a rename turns into the real one. A folder that does
not exist is empty.

It reads the folder independently of the api's own code, as the learner's editor would.
"""

import json
import sys
from datetime import date, datetime
from pathlib import Path

import yaml

FENCE = "---"


def _iso(value: object) -> str:
    if isinstance(value, datetime | date):
        return value.isoformat()
    return str(value)


def _front_matter(text: str) -> tuple[object, str]:
    """The front matter (or `None`) and the body."""
    lines = text.splitlines(keepends=True)
    if not lines or lines[0].rstrip("\r\n") != FENCE:
        return None, text
    for index, line in enumerate(lines[1:], start=1):
        if line.rstrip("\r\n") == FENCE:
            try:
                meta = yaml.safe_load("".join(lines[1:index]))
            except yaml.YAMLError:
                meta = None
            return (meta if isinstance(meta, dict) else None), "".join(lines[index + 1 :])
    return None, text


def snapshot(folder: Path) -> dict[str, dict[str, object]]:
    files: dict[str, dict[str, object]] = {}
    if not folder.is_dir():
        return files
    for path in sorted(folder.rglob("*")):
        if not path.is_file() or path.name.startswith("."):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        entry: dict[str, object] = {"text": text}
        if path.suffix == ".md":
            entry["meta"], entry["body"] = _front_matter(text)
        elif path.suffix == ".json":
            try:
                entry["json"] = json.loads(text)
            except json.JSONDecodeError:
                entry["json"] = None
        files[path.relative_to(folder).as_posix()] = entry
    return files


def main(argv: list[str]) -> int:
    match argv:
        case [_, folder]:
            json.dump(snapshot(Path(folder)), sys.stdout, default=_iso, ensure_ascii=False)
        case _:
            print(f"usage: {argv[0]} <folder>", file=sys.stderr)
            return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
