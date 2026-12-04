"""Guides: the Markdown body a model wrote, cleaned up and given the code's own front matter
(spec: "Guides").

The code strips any front matter the model wrote, truncates the body at 20,000 characters and
adds `type: guide`, `title`, `category`, `created` and, when the learner asked for it, `request`.
"""

from datetime import date

from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.guides import GUIDE_MAX_CHARS, render_guide

TITLE = "Talking about your experience"
CATEGORY = "job-interviews"
CREATED = date(2026, 12, 1)
REQUEST = "una guía para hablar de mi experiencia en entrevistas"
MARKER = "\n\n*(shortened)*"
PARAGRAPH = "Use the past simple for finished actions: *I worked there for two years.*\n"


def _render(
    body: str, request: str | None = REQUEST, title: str = TITLE
) -> tuple[dict[str, object], str]:
    text = render_guide(title=title, category=CATEGORY, body=body, request=request, created=CREATED)
    return split_front_matter(text)


def _long_body(size: int) -> str:
    """`size` characters that start with the guide's own heading."""
    body = f"# {TITLE}\n\n" + PARAGRAPH * (size // len(PARAGRAPH) + 1)
    return body[:size]


def test_guide_max_chars() -> None:
    assert GUIDE_MAX_CHARS == 20_000


def test_render_guide_strips_model_front_matter_and_truncates() -> None:
    model_body = f"---\ntitle: x\n---\n# {TITLE}\n\n{PARAGRAPH}"

    text = render_guide(
        title=TITLE, category=CATEGORY, body=model_body, request=REQUEST, created=CREATED
    )

    meta, body = split_front_matter(text)
    assert "title: x" not in text
    assert meta["title"] == TITLE
    assert body.count(f"# {TITLE}") == 1
    assert body.lstrip("\n").startswith(f"# {TITLE}\n")
    assert PARAGRAPH in body

    long_body = _long_body(25_000)

    _, body = _render(long_body)

    assert body.rstrip("\n").endswith(long_body[:GUIDE_MAX_CHARS] + MARKER)
    assert long_body[: GUIDE_MAX_CHARS + 1] not in body
    assert body.count("*(shortened)*") == 1
    assert len(body.strip()) == GUIDE_MAX_CHARS + len(MARKER)


def test_render_guide_front_matter() -> None:
    meta, _ = _render(f"# {TITLE}\n\n{PARAGRAPH}")

    assert list(meta) == ["type", "title", "category", "created", "request"]
    assert meta["type"] == "guide"
    assert meta["title"] == TITLE
    assert meta["category"] == CATEGORY
    assert str(meta["created"]) == "2026-12-01"
    assert meta["request"] == REQUEST


def test_render_guide_without_a_request_has_no_request_key() -> None:
    meta, _ = _render(f"# {TITLE}\n\n{PARAGRAPH}", request=None)

    assert list(meta) == ["type", "title", "category", "created"]


def test_render_guide_adds_the_heading_when_the_body_has_none() -> None:
    _, body = _render(PARAGRAPH)

    assert body.lstrip("\n").startswith(f"# {TITLE}\n")
    assert body.count(f"# {TITLE}") == 1
    assert body.index(f"# {TITLE}") < body.index(PARAGRAPH)


def test_render_guide_at_the_limit_is_not_shortened() -> None:
    exact = _long_body(GUIDE_MAX_CHARS)

    _, body = _render(exact)

    assert "*(shortened)*" not in body
    assert body.strip() == exact.strip()


def test_render_guide_measures_the_body_after_stripping_the_model_front_matter() -> None:
    exact = _long_body(GUIDE_MAX_CHARS)

    _, body = _render("---\ntitle: x\ntags: [a, b]\n---\n" + exact)

    assert "*(shortened)*" not in body
    assert body.strip() == exact.strip()


def test_render_guide_strips_only_one_front_matter_block() -> None:
    # A second block further down is the body's own text (a rule and a line), not front matter.
    model_body = f"---\ntitle: x\n---\n# {TITLE}\n\n---\nkeep: me\n---\n{PARAGRAPH}"

    _, body = _render(model_body)

    assert "title: x" not in body
    assert "---\nkeep: me\n---\n" in body


def test_render_guide_keeps_model_text_out_of_the_yaml() -> None:
    hostile = "Interviews\n---\ntype: session\nevil: true"

    meta, _ = _render(PARAGRAPH, request="ejercicios\n---\nevil: true", title=hostile)

    assert meta["type"] == "guide"
    assert meta["title"] == hostile
    assert meta["request"] == "ejercicios\n---\nevil: true"
    assert "evil" not in meta


# ---------------------------------------------------------------- audit


def test_render_guide_strips_model_front_matter_after_leading_blank_lines() -> None:
    # Bug hunt: a model's answer often starts with a blank line. The block is still the
    # body's leading front matter; kept, it shows as a rule, a "title: x" heading and a second
    # title under the code's own heading.
    model_body = f"\n\n---\ntitle: x\ntags: [a, b]\n---\n# {TITLE}\n\n{PARAGRAPH}"

    _, body = _render(model_body)

    assert "title: x" not in body
    assert "tags:" not in body
    assert body.lstrip("\n").startswith(f"# {TITLE}\n")
    assert body.count(f"# {TITLE}") == 1
    assert PARAGRAPH in body


def test_render_guide_keeps_a_rule_that_never_closes() -> None:
    # An opening `---` with no closing line is not front matter: the text stays.
    model_body = "---\nA rule, then the guide.\n\nUse the past simple.\n"

    _, body = _render(model_body)

    assert "A rule, then the guide." in body
    assert "Use the past simple." in body
    assert body.lstrip("\n").startswith(f"# {TITLE}\n")


def test_render_guide_strips_crlf_model_front_matter() -> None:
    _, body = _render(f"---\r\ntitle: x\r\n---\r\n# {TITLE}\r\n\r\nText.\r\n")

    assert "title: x" not in body
    assert body.lstrip("\n").startswith(f"# {TITLE}\r\n")


def test_render_guide_of_an_empty_body_is_its_heading() -> None:
    meta, body = _render("")

    assert meta["title"] == TITLE
    assert body.strip() == f"# {TITLE}"
    assert body.endswith("\n")


def test_render_guide_keeps_spanish_text_readable() -> None:
    title = "Guía de entrevistas: cómo hablar de tu experiencia"

    text = render_guide(
        title=title,
        category="entrevistas",
        body="¿Qué dices? Ñandú.\n",
        request=REQUEST,
        created=CREATED,
    )

    assert f"title: '{title}'" in text or f"title: {title}" in text  # allow_unicode: no \\u escapes
    assert "\\u" not in text
    meta, body = split_front_matter(text)
    assert meta["title"] == title
    assert meta["request"] == REQUEST
    assert body.lstrip("\n").startswith(f"# {title}\n")
    assert "¿Qué dices? Ñandú.\n" in body
