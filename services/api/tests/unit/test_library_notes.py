"""A note's version, kind and title (spec: "API" → "Versions", "A note: reading mode").

The version is built from the file's stamp, so any change to the file changes it. The title is
the front matter's `title`, else the first `# ` heading, else the file name.
"""

from collections.abc import Mapping
from pathlib import PurePosixPath

import pytest

from vt_api.domain.library.notes import note_kind, note_title, version_of
from vt_contracts.library import NoteKind


def test_version_of_joins_mtime_and_size() -> None:
    assert version_of(5, 7) == "5-7"
    assert version_of(1_764_700_000_123_456_789, 0) == "1764700000123456789-0"


def test_any_change_to_the_stamp_changes_the_version() -> None:
    # Review Focus 5: a file replaced by another with a new mtime and the same size.
    assert version_of(5, 7) != version_of(6, 7)
    assert version_of(5, 7) != version_of(5, 8)


# ---------------------------------------------------------------- kind


@pytest.mark.parametrize(
    ("path", "properties", "kind"),
    [
        ("sessions/2026-12-02-1532.md", {"type": "session"}, "session"),
        ("notes/talk.md", {"type": "session"}, "session"),
        ("exercises/past-simple.md", None, "exercises"),
        ("exercises/past-simple.md", {"key": "past-simple"}, "exercises"),
        ("notes/my-drills.md", {"type": "exercises"}, "exercises"),
        ("notes/interviews.md", {"type": "guide"}, "guide"),
        ("guides/interviews/talking-about-work.md", None, "guide"),
        ("guides/interviews/talking-about-work.md", {}, "guide"),
        ("progress.md", None, "progress"),
        ("progress.md", {"type": "progress"}, "progress"),
        ("notes/a.md", None, "note"),
        ("notes/a.md", {}, "note"),
        ("a.md", {"type": "recipe"}, "note"),
        ("a.md", {"type": 5}, "note"),
        ("notes/progress.md", None, "note"),  # only the folder's own progress.md
        ("sessions/hand-written.md", None, "note"),  # no `type: session`: not a session
    ],
)
def test_note_kind(path: str, properties: Mapping[str, object] | None, kind: NoteKind) -> None:
    assert note_kind(PurePosixPath(path), properties) == kind


# ---------------------------------------------------------------- title

PATH = PurePosixPath("notes/my plan.md")


def test_the_title_comes_from_the_front_matter_first() -> None:
    title = note_title(PATH, {"title": "Practising a job interview"}, "\n# A heading\n\nText.\n")

    assert title == "Practising a job interview"


def test_else_the_title_is_the_first_level_1_heading() -> None:
    body = "\nSome text first.\n\n## Set 1 · 2026-12-01\n\n# Past simple\n\n# Another\n"

    assert note_title(PATH, None, body) == "Past simple"
    assert note_title(PATH, {"type": "exercises"}, body) == "Past simple"


@pytest.mark.parametrize(
    "body",
    ["", "Just text.\n", "## Only a level 2 heading\n", "#hashtag, not a heading\n"],
    ids=["empty", "no heading", "level 2", "hashtag"],
)
def test_else_the_title_is_the_file_name(body: str) -> None:
    assert note_title(PATH, None, body) == "my plan"
    assert note_title(PATH, {}, body) == "my plan"


def test_the_title_keeps_what_the_learner_wrote() -> None:
    path = PurePosixPath("Guía #2 100%?.md")

    assert note_title(path, None, "") == "Guía #2 100%?"
    assert note_title(path, None, "# ¿Qué tal? 🙂\n") == "¿Qué tal? 🙂"


# ---------------------------------------------------------------- audit: hand-made front matter


@pytest.mark.parametrize(
    ("path", "properties", "kind"),
    [
        ("notes/a.md", {"type": ["session"]}, "note"),
        ("notes/a.md", {"type": {"name": "session"}}, "note"),
        ("exercises/a.md", {"type": ["guide"]}, "exercises"),
        ("guides/a.md", {"type": {"a": 1}}, "guide"),
        ("notes/a.md", {"type": None}, "note"),
        ("notes/a.md", {"type": True}, "note"),
        ("notes/a.md", {"type": ""}, "note"),
    ],
    ids=[
        "list",
        "mapping",
        "list under exercises",
        "mapping under guides",
        "null",
        "bool",
        "empty",
    ],
)
def test_a_type_that_is_not_text_falls_back_to_the_folder(
    path: str, properties: Mapping[str, object], kind: NoteKind
) -> None:
    # A list or a mapping cannot be looked up among the kinds (it is unhashable): a hand-made
    # `type:` must not make the file view or the panel answer 500.
    assert note_kind(PurePosixPath(path), properties) == kind


@pytest.mark.parametrize(
    ("path", "properties", "kind"),
    [
        ("exercises.md", None, "note"),  # a file at the root named like the folder
        ("guides.md", None, "note"),
        ("exercises-old/a.md", None, "note"),  # a folder whose name starts the same
        ("guidesx/a.md", None, "note"),
        ("notes/exercises/a.md", None, "note"),  # only the top-level folders
        ("notes/guides/a.md", None, "note"),
        ("exercises/sub/a.md", None, "exercises"),  # anywhere under the folder
        ("guides/interviews/deep/a.md", None, "guide"),
        ("notes/progress-log.md", {"type": "progress"}, "note"),  # only the folder's own
        ("notes/a.md", {"type": "note"}, "note"),
    ],
)
def test_note_kind_by_folder_audit(
    path: str, properties: Mapping[str, object] | None, kind: NoteKind
) -> None:
    assert note_kind(PurePosixPath(path), properties) == kind


@pytest.mark.parametrize(
    "title",
    [["A", "list"], {"en": "Plan"}, None, "", "   "],
    ids=["list", "mapping", "null", "empty", "spaces"],
)
def test_a_title_that_is_not_usable_text_falls_back_to_the_heading(title: object) -> None:
    assert note_title(PATH, {"title": title}, "# Past simple\n") == "Past simple"
    assert note_title(PATH, {"title": title}, "") == "my plan"


def test_a_front_matter_title_is_trimmed() -> None:
    assert (
        note_title(PATH, {"title": "  Practising  interviews \n"}, "") == "Practising  interviews"
    )


@pytest.mark.parametrize(
    "body",
    [
        "#\n# Past simple\n",
        "#   \n# Past simple\n",
        "# \t \n\n# Past simple\n",
        "\r\n# Past simple\r\n\r\nText.\r\n",
        "Intro\r# Past simple\r",
    ],
    ids=["bare hash", "hash and spaces", "hash and a tab", "CRLF", "CR"],
)
def test_an_empty_heading_is_skipped_and_line_ends_are_not_kept(body: str) -> None:
    assert note_title(PATH, None, body) == "Past simple"


@pytest.mark.parametrize("body", ["#\n", "#   \n", "# \r\n"], ids=["bare", "spaces", "CRLF"])
def test_only_empty_headings_give_the_file_name(body: str) -> None:
    assert note_title(PATH, None, body) == "my plan"


def test_the_file_name_drops_only_the_md_extension() -> None:
    assert note_title(PurePosixPath("guides/phrasal.verbs.get.md"), None, "") == "phrasal.verbs.get"
    assert note_title(PurePosixPath("sessions/2026-12-02-1532.md"), {}, "") == "2026-12-02-1532"
