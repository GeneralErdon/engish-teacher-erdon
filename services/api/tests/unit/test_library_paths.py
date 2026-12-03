"""Library paths, new names, the note-taker's protected places and trash names (spec: "API" →
"Paths", "The tree"; plan: Global Constraints).

A path is relative and POSIX, at most 1024 characters, with no empty segment, no `..`, no
leading `/`, no NUL or `\\` and no segment starting with `.`. Breaking a rule raises
`LibraryPathError`, whose message is the 422's `detail`.
"""

import unicodedata
from pathlib import PurePosixPath
from typing import Literal

import pytest

from vt_api.domain.library.paths import (
    NAME_MAX,
    PATH_MAX,
    PROTECTED_REASON,
    LibraryPathError,
    library_path,
    note_name,
    protection,
    trash_target,
)
from vt_contracts.library import LIBRARY_PATH_MAX

# Ten 99-character folders, then a 24-character file name: 1024 characters in all, and no
# segment is longer than a new name may be.
LONGEST_PATH = ("a" * 99 + "/") * 10 + "b" * 21 + ".md"


def test_the_limits_and_the_reason_are_fixed() -> None:
    assert PROTECTED_REASON == "The note-taker keeps this here."
    assert NAME_MAX == 120
    assert PATH_MAX == 1024
    assert issubclass(LibraryPathError, ValueError)


# ---------------------------------------------------------------- library paths


@pytest.mark.parametrize(
    "raw", ["notes/a b.md", "Guía #2 100%?.md", "sessions", "guides/Guía de entrevistas"]
)
def test_library_path_accepts_names_people_write(raw: str) -> None:
    assert library_path(raw) == PurePosixPath(raw)


def test_library_path_accepts_1024_characters() -> None:
    assert len(LONGEST_PATH) == PATH_MAX

    assert library_path(LONGEST_PATH, note=True) == PurePosixPath(LONGEST_PATH)


@pytest.mark.parametrize(
    "raw",
    [
        "",
        "/a.md",
        "a/../b.md",
        ".tutor/state.json",
        "a/.hidden/b.md",
        "a\\b.md",
        "a\x00.md",
        "a//b.md",
        LONGEST_PATH[:-3] + "x.md",  # 1025 characters
    ],
    ids=[
        "empty",
        "absolute",
        "parent",
        "the agent's records",
        "dot folder",
        "backslash",
        "NUL",
        "empty segment",
        "1025 characters",
    ],
)
def test_library_path_refuses_what_leaves_the_folder_or_hides(raw: str) -> None:
    with pytest.raises(LibraryPathError) as refused:
        library_path(raw)

    assert str(refused.value)  # the 422's detail


def test_a_1025_character_path_is_one_too_many() -> None:
    assert len(LONGEST_PATH[:-3] + "x.md") == PATH_MAX + 1


def test_a_note_path_ends_in_md() -> None:
    assert library_path("notes/a.md", note=True) == PurePosixPath("notes/a.md")

    with pytest.raises(LibraryPathError):
        library_path("a.txt", note=True)
    with pytest.raises(LibraryPathError):
        library_path("notes", note=True)


# ---------------------------------------------------------------- new names


@pytest.mark.parametrize(
    ("name", "result"),
    [
        (" Plan ", "Plan.md"),
        ("x.md", "x.md"),
        ("Guía #2 100%?", "Guía #2 100%?.md"),
        ("a" * 117 + ".md", "a" * 117 + ".md"),  # 120 characters
    ],
)
def test_note_name_trims_and_adds_md(name: str, result: str) -> None:
    assert note_name(name) == result


@pytest.mark.parametrize(
    "name",
    ["a/b", ".x", "", "   ", "a\\b", "a\x00b", "a" * 121],
    ids=["slash", "leading dot", "empty", "only spaces", "backslash", "NUL", "121 characters"],
)
def test_note_name_refuses_what_is_not_one_name(name: str) -> None:
    with pytest.raises(LibraryPathError) as refused:
        note_name(name)

    assert str(refused.value)


# ---------------------------------------------------------------- the note-taker's places


type Kind = Literal["file", "folder"]


@pytest.mark.parametrize(
    ("path", "kind", "expected"),
    [
        ("sessions", "folder", (PROTECTED_REASON, PROTECTED_REASON)),
        ("exercises", "folder", (PROTECTED_REASON, PROTECTED_REASON)),
        ("guides", "folder", (PROTECTED_REASON, PROTECTED_REASON)),
        ("progress.md", "file", (PROTECTED_REASON, PROTECTED_REASON)),
        # Exercise files are named by their mistake key: they may go, but not change name.
        ("exercises/past-simple.md", "file", (PROTECTED_REASON, None)),
        ("sessions/2026-12-02-1532.md", "file", (None, None)),
        ("guides/x", "folder", (None, None)),
        ("guides/x/talking-about-work.md", "file", (None, None)),
        ("notes/a.md", "file", (None, None)),
        ("notes", "folder", (None, None)),
        ("sessions/x", "folder", (None, None)),  # a folder the learner made inside sessions/
    ],
)
def test_protection(path: str, kind: Kind, expected: tuple[str | None, str | None]) -> None:
    assert protection(PurePosixPath(path), kind) == expected


# ---------------------------------------------------------------- trash names


def test_trash_target_keeps_the_entrys_path() -> None:
    assert trash_target(PurePosixPath("a/b.md"), "file", ()) == PurePosixPath(".trash/a/b.md")
    assert trash_target(PurePosixPath("a/c"), "folder", set()) == PurePosixPath(".trash/a/c")


def test_trash_target_numbers_a_taken_file_before_its_extension() -> None:
    taken = {".trash/a/b.md"}

    assert trash_target(PurePosixPath("a/b.md"), "file", taken) == PurePosixPath(".trash/a/b 2.md")

    taken.add(".trash/a/b 2.md")

    assert trash_target(PurePosixPath("a/b.md"), "file", taken) == PurePosixPath(".trash/a/b 3.md")


def test_trash_target_numbers_a_taken_folder_at_the_end() -> None:
    assert trash_target(PurePosixPath("a/c"), "folder", {".trash/a/c"}) == PurePosixPath(
        ".trash/a/c 2"
    )
    # A dot inside a folder's name is not an extension.
    assert trash_target(PurePosixPath("a/v1.2"), "folder", {".trash/a/v1.2"}) == PurePosixPath(
        ".trash/a/v1.2 2"
    )


# ---------------------------------------------------------------- audit: odd paths


@pytest.mark.parametrize(
    "raw",
    [
        "a/",
        "notes/a.md/",
        "./a.md",
        "a/./b.md",
        ".",
        "..",
        "/",
        "//a.md",
        "a/..",
        "...",
        "notes/.md",
        ".trash/notes/a.md",
        "notes/.obsidian",
        "a\\..\\b.md",
    ],
    ids=[
        "trailing slash",
        "file with a trailing slash",
        "dot first",
        "dot inside",
        "dot",
        "dot dot",
        "root",
        "double slash first",
        "dot dot last",
        "three dots",
        "only an extension",
        "the trash",
        "a dot folder inside",
        "windows parent",
    ],
)
def test_library_path_refuses_what_a_path_object_would_normalise(raw: str) -> None:
    # `PurePosixPath` turns "a/" into "a", "./a.md" into "a.md" and "//a.md" into a path with a
    # root: a check made after building the path would let these through.
    with pytest.raises(LibraryPathError):
        library_path(raw)


@pytest.mark.parametrize(
    "raw",
    [
        "notes/a..b.md",  # two dots inside a name are not a parent
        "notes/v1.2/a.b.md",
        "notes/a.md.md",
        "%2e%2e/a.md",  # never decoded here: a folder literally named "%2e%2e"
        "notes/~/$HOME.md",
        "notes/a b/c d.md",
    ],
)
def test_library_path_accepts_dots_and_signs_inside_names(raw: str) -> None:
    assert library_path(raw, note=raw.endswith(".md")) == PurePosixPath(raw)


def test_library_path_keeps_a_name_as_it_is_written() -> None:
    # A file the tree listed in decomposed form (as macOS writes names) must open under that
    # same name: normalising it would point at a file that does not exist on Linux.
    decomposed = unicodedata.normalize("NFD", "notes/Guía.md")

    path = library_path(decomposed, note=True)

    assert str(path) == decomposed
    assert str(path) != unicodedata.normalize("NFC", decomposed)


def test_the_length_counts_characters_not_bytes() -> None:
    # 1024 accented characters are 2048 bytes in UTF-8, and still a valid path.
    longest = ("é" * 99 + "/") * 10 + "é" * 21 + ".md"

    assert len(longest) == PATH_MAX
    assert library_path(longest, note=True) == PurePosixPath(longest)


def test_the_domain_and_the_contract_share_the_path_limit() -> None:
    # Otherwise the 422 for a long path would come from the body's validation for some lengths
    # and from the library's rules for others.
    assert PATH_MAX == LIBRARY_PATH_MAX


@pytest.mark.parametrize(
    "raw",
    ["notes/a.md.txt", "notes/a", "a.md/b", "notes/a.md "],
    ids=["another extension last", "no extension", "md folder", "trailing space"],
)
def test_a_note_path_ends_in_md_exactly(raw: str) -> None:
    with pytest.raises(LibraryPathError):
        library_path(raw, note=True)


# ---------------------------------------------------------------- audit: new names


@pytest.mark.parametrize(
    ("name", "result"),
    [
        ("a" * 117, "a" * 117 + ".md"),  # 120 once ".md" is added
        ("\tPlan\n", "Plan.md"),
        ("  mi  nota  ", "mi  nota.md"),  # only the ends are trimmed
        ("a.b", "a.b.md"),
        ("a..b", "a..b.md"),
        ("notes.md.md", "notes.md.md"),
    ],
    ids=["120 with md", "tab and newline", "inner spaces", "dot inside", "two dots", "md twice"],
)
def test_note_name_audit(name: str, result: str) -> None:
    assert note_name(name) == result


@pytest.mark.parametrize(
    "name",
    ["a" * 118, "  .x", ".md", "..", "."],
    ids=["121 with md", "dot after spaces", "only an extension", "dot dot", "dot"],
)
def test_note_name_refuses_audit(name: str) -> None:
    # The limit counts the name as it will be written, ".md" included (brief: "trims; adds
    # .md; checks NAME_MAX").
    with pytest.raises(LibraryPathError):
        note_name(name)


@pytest.mark.parametrize(
    "name", [" Plan ", "Guía #2 100%?", "a..b", "x.md", "  mi  nota  ", "a" * 117, "100%"]
)
def test_every_name_note_name_gives_is_a_valid_note_path(name: str) -> None:
    # The tree creates `<folder>/<note_name(...)>`: a name it accepts must pass the path rules.
    created = f"notes/{note_name(name)}"

    assert library_path(created, note=True) == PurePosixPath(created)


# ---------------------------------------------------------------- audit: protected places


@pytest.mark.parametrize(
    ("path", "kind"),
    [
        ("notes/progress.md", "file"),  # only the folder's own progress.md
        ("notes/sessions", "folder"),  # only the top-level folders
        ("guides/exercises", "folder"),
        ("notes/exercises/a.md", "file"),  # not directly in the top-level exercises/
        ("exercises/sub/a.md", "file"),  # a learner's folder inside exercises/
        ("exercises/sub", "folder"),
        ("sessions/2026-12-02-1532", "folder"),
        ("sessions.md", "file"),
        ("progress", "folder"),
    ],
)
def test_only_the_note_takers_own_places_are_protected(path: str, kind: Kind) -> None:
    assert protection(PurePosixPath(path), kind) == (None, None)


# ---------------------------------------------------------------- audit: trash names


@pytest.mark.parametrize(
    ("path", "kind", "taken", "expected"),
    [
        ("a/README", "file", {".trash/a/README"}, ".trash/a/README 2"),
        ("a/a.b.md", "file", {".trash/a/a.b.md"}, ".trash/a/a.b 2.md"),  # the last extension
        ("b.md", "file", {".trash/b.md"}, ".trash/b 2.md"),  # at the root
        ("a/b 2.md", "file", {".trash/a/b 2.md"}, ".trash/a/b 2 2.md"),
        ("a/notes.md", "folder", {".trash/a/notes.md"}, ".trash/a/notes.md 2"),
        ("v1.2/README", "file", {".trash/v1.2/README"}, ".trash/v1.2/README 2"),
        (
            "a/Guía #2 100%?.md",
            "file",
            {".trash/a/Guía #2 100%?.md"},
            ".trash/a/Guía #2 100%? 2.md",
        ),
    ],
    ids=[
        "no extension",
        "dotted name",
        "root file",
        "already numbered",
        "folder named like a note",
        "dotted folder above",
        "signs and accents",
    ],
)
def test_trash_target_audit(path: str, kind: Kind, taken: set[str], expected: str) -> None:
    assert trash_target(PurePosixPath(path), kind, taken) == PurePosixPath(expected)


def test_trash_target_takes_the_first_free_number() -> None:
    path = PurePosixPath("a/b.md")

    assert trash_target(path, "file", [".trash/a/b.md", ".trash/a/b 3.md"]) == PurePosixPath(
        ".trash/a/b 2.md"
    )
    assert trash_target(
        path, "file", [".trash/a/b.md", ".trash/a/b 2.md", ".trash/a/b 4.md"]
    ) == PurePosixPath(".trash/a/b 3.md")


def test_trash_target_counts_only_the_same_place() -> None:
    # The same name elsewhere in the trash does not take the entry's place.
    taken = {".trash/b.md", ".trash/c/b.md", ".trash/a/b.md/x"}

    assert trash_target(PurePosixPath("a/b.md"), "file", taken) == PurePosixPath(".trash/a/b.md")


@pytest.mark.parametrize("path", ["a/b/c.md", "c.md", "sessions/2026-12-02-1532.md"])
def test_trash_target_stays_in_the_trash_and_keeps_the_folders(path: str) -> None:
    source = PurePosixPath(path)

    target = trash_target(source, "file", {f".trash/{path}"})

    assert target.parts[0] == ".trash"
    assert target.parent == PurePosixPath(".trash") / source.parent


# ---------------------------------------------------------------- ruling: controls and blank names
# Coordinator's ruling on the Task 1 audit (question 6): a library path or a new name refuses any
# C0 control character (U+0000-U+001F) or DEL (U+007F), and a segment made only of spaces. A new
# name is still trimmed first: only control characters left inside it are refused.

CONTROLS = [chr(code) for code in range(0x20)] + ["\x7f"]
CONTROL_IDS = [f"U+{ord(char):04X}" for char in CONTROLS]


def _accepted_paths(*raws: str) -> list[str]:
    accepted: list[str] = []
    for raw in raws:
        try:
            library_path(raw)
        except LibraryPathError:
            continue
        accepted.append(raw)
    return accepted


def _accepted_names(*names: str) -> list[str]:
    accepted: list[str] = []
    for name in names:
        try:
            note_name(name)
        except LibraryPathError:
            continue
        accepted.append(name)
    return accepted


@pytest.mark.parametrize("char", CONTROLS, ids=CONTROL_IDS)
def test_library_path_refuses_every_control_character(char: str) -> None:
    # Inside a name, first in a folder's name and last in a file's name.
    assert _accepted_paths(f"notes/a{char}b.md", f"{char}notes/a.md", f"notes/a.md{char}") == []


@pytest.mark.parametrize("char", CONTROLS, ids=CONTROL_IDS)
def test_note_name_refuses_a_control_character_left_inside(char: str) -> None:
    assert _accepted_names(f"Plan{char}B", f"a{char}b.md") == []


@pytest.mark.parametrize(
    ("name", "result"),
    [
        ("\tPlan\n", "Plan.md"),
        ("\r\nPlan\r\n", "Plan.md"),
        (" \t Plan B \t ", "Plan B.md"),
    ],
    ids=["tab and newline", "CRLF", "spaces and tabs"],
)
def test_control_whitespace_around_a_name_is_still_trimmed(name: str, result: str) -> None:
    assert note_name(name) == result


@pytest.mark.parametrize(
    "raw",
    [" ", "   ", "a/ /b.md", " /a.md", "notes/   ", "notes/ /  /a.md"],
    ids=["one space", "spaces", "middle", "first", "last", "two"],
)
def test_library_path_refuses_a_segment_of_only_spaces(raw: str) -> None:
    with pytest.raises(LibraryPathError) as refused:
        library_path(raw)

    assert str(refused.value)


@pytest.mark.parametrize("name", ["   ", "   .md"], ids=["spaces", "spaces then md"])
def test_note_name_refuses_a_blank_name(name: str) -> None:
    with pytest.raises(LibraryPathError):
        note_name(name)


@pytest.mark.parametrize("raw", ["notes/ draft /a b.md", "notes/a  b.md"])
def test_spaces_beside_other_characters_are_still_allowed(raw: str) -> None:
    # Only blank segments are refused, not names with spaces at their ends or inside.
    assert library_path(raw, note=True) == PurePosixPath(raw)
