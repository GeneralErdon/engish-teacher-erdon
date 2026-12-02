"""Guides: reference pages the Material task writes in Markdown. The code owns the front matter,
the file name and the folder; the body is model output, stored as given (the UI sanitises it)."""

from datetime import date
from typing import Final

from vt_api.domain.notebook.frontmatter import join_front_matter

GUIDE_MAX_CHARS: Final = 20_000
_SHORTENED: Final = "\n\n*(shortened)*"


def _without_front_matter(body: str) -> str:
    """`body` without one leading `---` block, which the model may have added on its own."""
    lines = body.splitlines(keepends=True)
    if not lines or lines[0].rstrip("\r\n") != "---":
        return body
    for index, line in enumerate(lines[1:], start=1):
        if line.rstrip("\r\n") == "---":
            return "".join(lines[index + 1 :])
    return body


def render_guide(
    *, title: str, category: str, body: str, request: str | None, created: date
) -> str:
    heading = " ".join(title.split())  # one line: a line break could add a heading
    content = _without_front_matter(body.lstrip("\n")).lstrip("\n")
    if len(content) > GUIDE_MAX_CHARS:
        content = content[:GUIDE_MAX_CHARS] + _SHORTENED
    if not content.startswith("# "):
        content = f"# {heading}\n\n{content}"
    if not content.endswith("\n"):
        content += "\n"
    meta: dict[str, object] = {
        "type": "guide",
        "title": title,
        "category": category,
        "created": created.isoformat(),
    }
    if request is not None:
        meta["request"] = request
    return join_front_matter(meta, "\n" + content)
