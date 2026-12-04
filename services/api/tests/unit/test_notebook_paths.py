"""Folder and file names in the learning folder (spec: "The folder", Review Focus 5).

Model text never becomes a path without `slugify`: `[a-z0-9-]`, at most 60 characters, never
empty, `.` or `..`. Session notes are named by their start time, with `-2`, `-3` on a collision.
"""

import posixpath
import re
from datetime import UTC, datetime, timedelta, timezone
from pathlib import PurePosixPath

import pytest
from hypothesis import given
from hypothesis import strategies as st

from vt_api.domain.notebook.paths import (
    EXERCISES_DIR,
    GUIDES_DIR,
    PROGRESS_FILE,
    SESSIONS_DIR,
    SLUG_MAX,
    STATE_FILE,
    exercises_path,
    guide_path,
    session_path,
    slugify,
)

SLUG = re.compile(r"[a-z0-9]+(-[a-z0-9]+)*")
BUENOS_AIRES = timezone(timedelta(hours=-3))
STARTED = datetime(2026, 12, 1, 15, 30, 12, tzinfo=BUENOS_AIRES)


def _inside(path: PurePosixPath, folder: PurePosixPath) -> bool:
    return not path.is_absolute() and ".." not in path.parts and path.parts[0] == folder.name


def test_folder_and_file_names_are_fixed() -> None:
    assert PurePosixPath("sessions") == SESSIONS_DIR
    assert PurePosixPath("exercises") == EXERCISES_DIR
    assert PurePosixPath("guides") == GUIDES_DIR
    assert PurePosixPath("progress.md") == PROGRESS_FILE
    assert PurePosixPath(".tutor/state.json") == STATE_FILE
    assert SLUG_MAX == 60


@pytest.mark.parametrize(
    ("text", "slug"),
    [
        ("Guía de entrevistas", "guia-de-entrevistas"),
        ("Pasado simple (irregular)", "pasado-simple-irregular"),
        ("../../etc", "etc"),
        ("!!!", "untitled"),
        ("a" * 80, "a" * 60),
    ],
)
def test_slugify_folds_and_bounds(text: str, slug: str) -> None:
    result = slugify(text)

    assert result == slug
    assert len(result) <= SLUG_MAX
    assert "/" not in result
    assert result not in {".", ".."}


def test_slugify_folds_accents_case_and_compatibility_forms() -> None:
    assert slugify("Ñandú ÉPICO") == "nandu-epico"
    # Full-width letters, space and digits, which NFKD folds to ASCII.
    assert slugify("\uff21\uff22\uff23\u3000\uff11\uff12\uff13") == "abc-123"
    assert slugify("  --Hello,   World!--  ") == "hello-world"


def test_slugify_strips_a_dash_left_by_the_cut() -> None:
    # 59 letters, a space, then more: the cut at 60 ends on the dash, which is stripped again.
    assert slugify("a" * 59 + " bcd") == "a" * 59


def test_slugify_falls_back() -> None:
    assert slugify("", fallback="Notes") == "notes"
    assert slugify("!!!", fallback="Mis notas") == "mis-notas"
    assert slugify("", fallback="") == "untitled"
    assert slugify("¿?", fallback="...") == "untitled"


@given(st.text(), st.text())
def test_any_text_gives_a_safe_slug(text: str, fallback: str) -> None:
    result = slugify(text, fallback=fallback)

    assert SLUG.fullmatch(result), result
    assert len(result) <= SLUG_MAX
    assert result not in {".", ".."}


def test_session_path_avoids_collisions() -> None:
    first = session_path(STARTED, ())
    assert first == PurePosixPath("sessions/2026-12-01-1530.md")

    second = session_path(STARTED, {str(first)})
    assert second == PurePosixPath("sessions/2026-12-01-1530-2.md")

    third = session_path(STARTED, {str(first), str(second)})
    assert third == PurePosixPath("sessions/2026-12-01-1530-3.md")


def test_session_path_uses_the_local_wall_clock_and_ignores_seconds() -> None:
    # 15:30:59 at -03:00 is 18:30 UTC; the name keeps the learner's local time.
    started = datetime(2026, 12, 1, 15, 30, 59, tzinfo=BUENOS_AIRES)

    assert session_path(started, ()) == PurePosixPath("sessions/2026-12-01-1530.md")


def test_session_path_takes_the_free_base_name_first() -> None:
    taken = {"sessions/2026-12-01-1530-2.md", "sessions/2026-12-01-1529.md", "progress.md"}

    assert session_path(STARTED, taken) == PurePosixPath("sessions/2026-12-01-1530.md")


def test_exercises_path_slugifies_the_key() -> None:
    assert exercises_path("past-simple-irregular") == PurePosixPath(
        "exercises/past-simple-irregular.md"
    )
    assert exercises_path("Pasado simple (irregular)") == PurePosixPath(
        "exercises/pasado-simple-irregular.md"
    )
    assert exercises_path("../../etc") == PurePosixPath("exercises/etc.md")
    assert exercises_path("!!!") == PurePosixPath("exercises/untitled.md")


def test_guide_path_slugifies_category_and_name() -> None:
    assert guide_path("Guía de entrevistas", "Talking about experience") == PurePosixPath(
        "guides/guia-de-entrevistas/talking-about-experience.md"
    )
    assert guide_path("../../etc", "../passwd") == PurePosixPath("guides/etc/passwd.md")


@pytest.mark.parametrize(
    "text", ["Guía de entrevistas", "Pasado simple (irregular)", "../../etc", "..", ".", "/", ""]
)
def test_material_paths_never_escape_their_folder(text: str) -> None:
    exercises = exercises_path(text)
    guide = guide_path(text, text)

    assert _inside(exercises, EXERCISES_DIR)
    assert len(exercises.parts) == 2
    assert _inside(guide, GUIDES_DIR)
    assert len(guide.parts) == 3
    for part in (*exercises.parts[1:], *guide.parts[1:]):
        assert part not in {"", ".", "..", ".md"}


# ---------------------------------------------------------------- audit: Review Focus 5


@pytest.mark.parametrize(
    ("text", "slug"),
    [
        ("¿Qué tal?", "que-tal"),
        ("Año nuevo", "ano-nuevo"),
        ("Pingüino", "pinguino"),
        ("Corrección de errores", "correccion-de-errores"),
        ("Verbos «modales»", "verbos-modales"),
        ("PHRASAL VERBS 101", "phrasal-verbs-101"),
    ],
)
def test_spanish_titles_slugify(text: str, slug: str) -> None:
    assert slugify(text) == slug


@pytest.mark.parametrize(
    "text",
    [
        "..\\..\\etc",
        "/etc/passwd",
        "~/.ssh/id_rsa",
        "C:\\Windows\\System32",
        "a\x00b",
        "\u2025",  # two dot leader: NFKD folds it to ".."
        "\uff0e\uff0e\uff0fetc",  # full-width "../": NFKD folds it to ASCII
        "%2e%2e%2fetc",
        ".hidden",
        ".tutor",
    ],
)
def test_path_tricks_give_a_plain_slug(text: str) -> None:
    result = slugify(text)

    assert SLUG.fullmatch(result), result
    assert _inside(exercises_path(text), EXERCISES_DIR)
    assert _inside(guide_path(text, text), GUIDES_DIR)


@given(st.text(), st.text())
def test_any_model_text_stays_inside_its_folder(category: str, name: str) -> None:
    exercises = exercises_path(name)
    guide = guide_path(category, name)

    assert _inside(exercises, EXERCISES_DIR)
    assert len(exercises.parts) == 2
    assert SLUG.fullmatch(exercises.stem)
    assert exercises.suffix == ".md"
    assert _inside(guide, GUIDES_DIR)
    assert len(guide.parts) == 3
    assert SLUG.fullmatch(guide.parts[1])
    assert SLUG.fullmatch(guide.stem)
    assert guide.suffix == ".md"


def test_fixed_paths_are_relative_and_normal() -> None:
    for path in (SESSIONS_DIR, EXERCISES_DIR, GUIDES_DIR, PROGRESS_FILE, STATE_FILE):
        assert not path.is_absolute()
        assert ".." not in path.parts
        assert posixpath.normpath(str(path)) == str(path)


@given(
    st.datetimes(
        min_value=datetime(2000, 1, 1),
        max_value=datetime(2100, 1, 1),
        timezones=st.just(BUENOS_AIRES) | st.just(UTC),
    ),
    st.integers(min_value=0, max_value=5),
)
def test_session_paths_stay_in_sessions(started: datetime, taken_count: int) -> None:
    base = session_path(started, ())
    taken = {str(base)} | {f"{str(base)[:-3]}-{n}.md" for n in range(2, taken_count + 2)}

    path = session_path(started, taken)

    assert _inside(path, SESSIONS_DIR)
    assert len(path.parts) == 2
    assert re.fullmatch(r"\d{4}-\d{2}-\d{2}-\d{4}(-\d+)?\.md", path.name)
    assert str(path) not in taken
