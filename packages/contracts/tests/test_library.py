"""The library: the `/v1/library` REST API between the UI and `api` (spec: "API").

Every model is frozen; request bodies refuse fields they do not know (`extra="forbid"`).
"""

import pytest
from pydantic import BaseModel, ValidationError

import vt_contracts.library as library
from vt_contracts.library import (
    CheckRequest,
    Dashboard,
    ExerciseItemView,
    FileWrite,
    FolderListing,
    LibraryConflict,
    LibraryFile,
    LibraryTree,
    MoveRequest,
    MoveResult,
    NewFolder,
    Protection,
    SearchResults,
    SearchSnippet,
    TrashResult,
    TreeEntry,
)

REASON = "The note-taker keeps this here."

FILE: dict[str, object] = {
    "path": "exercises/past-simple-irregular.md",
    "text": "---\ntype: exercises\n---\n\n# Past simple\n\n## Set 1 · 2026-12-01\n",
    "version": "1764700000000000000-42",
    "title": "Past simple",
    "kind": "exercises",
    "properties": {
        "type": "exercises",
        "tags": ["verbs", "past"],
        "created": "2026-12-01",
        "set": 1,
        "nested": {"a": None, "b": [1.5, True]},
    },
    "properties_error": None,
    "items": [
        {"id": "past-simple-irregular/1/1", "set": 1, "number": 1, "verdict": "right"},
        {"id": "past-simple-irregular/1/2", "set": 1, "number": 2, "verdict": "wrong"},
        {"id": "past-simple-irregular/1/3", "set": 1, "number": 3, "verdict": None},
    ],
    "checkable": 1,
    "checking": False,
    "check_error": None,
    "notes_pending": False,
    "protection": {"rename": REASON, "delete": None},
}

DASHBOARD: dict[str, object] = {
    "streak_days": 3,
    "practised_today": True,
    "week_sessions": 4,
    "week_minutes": 35,
    "exercises": {"judged": 2, "right": 1, "to_do": 1},
    "goals": [
        {"id": "g1", "title": "Talk about my job in an interview"},
        {"id": None, "title": "A goal written by hand"},
    ],
    "goals_error": None,
    "mistakes": [
        {
            "key": "past-simple-irregular",
            "label": "Irregular past simple",
            "sessions": 3,
            "exercises_path": "exercises/past-simple-irregular.md",
        },
        {"key": "articles", "label": "Articles", "sessions": 2, "exercises_path": None},
    ],
    "recent": [
        {
            "path": "sessions/2026-12-02-1532.md",
            "kind": "session",
            "title": "A job interview",
            "modified": "2026-12-02T15:55:00-03:00",
        }
    ],
}

REQUEST_BODIES: list[tuple[type[BaseModel], dict[str, object]]] = [
    (FileWrite, {"path": "notes/a.md", "text": "Hello", "version": "5-7"}),
    (NewFolder, {"path": "notes"}),
    (MoveRequest, {"source": "notes/a.md", "target": "notes/b.md"}),
    (CheckRequest, {"path": "exercises/past-simple-irregular.md"}),
]


def _models() -> list[type[BaseModel]]:
    return [
        value
        for value in vars(library).values()
        if isinstance(value, type)
        and issubclass(value, BaseModel)
        and value.__module__ == library.__name__
    ]


# ---------------------------------------------------------------- every model


def test_the_module_has_every_model_of_the_brief() -> None:
    names = {model.__name__ for model in _models()}

    assert {
        "Protection",
        "TreeEntry",
        "LibraryTree",
        "ExerciseItemView",
        "LibraryFile",
        "FileWrite",
        "LibraryConflict",
        "NewFolder",
        "MoveRequest",
        "MoveResult",
        "TrashResult",
        "SearchSnippet",
        "SearchResult",
        "SearchResults",
        "ExerciseStats",
        "GoalView",
        "MistakeView",
        "RecentNote",
        "Dashboard",
        "CheckRequest",
        "FolderListing",
    } <= names


def test_every_model_is_frozen() -> None:
    assert [model.__name__ for model in _models() if not model.model_config.get("frozen")] == []


def test_a_frozen_model_refuses_a_change() -> None:
    protection = Protection()
    write = FileWrite(path="notes/a.md", text="Hello", version=None)

    with pytest.raises(ValidationError):
        protection.rename = REASON  # type: ignore[misc]
    with pytest.raises(ValidationError):
        write.text = "Bye"  # type: ignore[misc]


# ---------------------------------------------------------------- request bodies


@pytest.mark.parametrize(
    ("model", "body"), REQUEST_BODIES, ids=[model.__name__ for model, _ in REQUEST_BODIES]
)
def test_request_bodies_refuse_unknown_fields(
    model: type[BaseModel], body: dict[str, object]
) -> None:
    model.model_validate(body)

    with pytest.raises(ValidationError):
        model.model_validate(body | {"extra": 1})
    assert model.model_json_schema(mode="validation")["additionalProperties"] is False


def test_file_write_text_is_at_most_a_million_characters() -> None:
    assert len(FileWrite(path="a.md", text="a" * 1_000_000, version=None).text) == 1_000_000
    # Characters, not bytes: a Spanish note takes two bytes per accent.
    assert len(FileWrite(path="a.md", text="é" * 1_000_000, version=None).text) == 1_000_000

    with pytest.raises(ValidationError):
        FileWrite(path="a.md", text="a" * 1_000_001, version=None)


def test_file_write_text_may_be_empty() -> None:
    # A new note is created empty (spec: "A new note is `<name>.md`, created empty").
    assert FileWrite(path="notes/new.md", text="", version=None).text == ""


def test_file_write_path_is_1_to_1024_characters() -> None:
    path = "a" * 1021 + ".md"

    assert FileWrite(path=path, text="", version=None).path == path
    for bad in ("", path + "x"):
        with pytest.raises(ValidationError):
            FileWrite(path=bad, text="", version=None)


def test_file_write_carries_the_version_it_was_based_on() -> None:
    # `null` means "create, only if absent"; the field is always sent, so the UI must choose.
    assert (
        FileWrite.model_validate_json(
            '{"path": "notes/a.md", "text": "x", "version": null}'
        ).version
        is None
    )
    assert (
        FileWrite.model_validate_json(
            '{"path": "notes/a.md", "text": "x", "version": "5-7"}'
        ).version
        == "5-7"
    )

    with pytest.raises(ValidationError):
        FileWrite.model_validate({"path": "notes/a.md", "text": "x"})


@pytest.mark.parametrize(
    ("model", "required"),
    [
        (FileWrite, {"path", "text", "version"}),
        (NewFolder, {"path"}),
        (MoveRequest, {"source", "target"}),
        (CheckRequest, {"path"}),
    ],
    ids=["FileWrite", "NewFolder", "MoveRequest", "CheckRequest"],
)
def test_request_bodies_publish_exactly_their_fields(
    model: type[BaseModel], required: set[str]
) -> None:
    schema = model.model_json_schema(mode="validation")

    assert set(schema["properties"]) == required
    assert set(schema["required"]) == required


def test_move_request_names_its_ends_source_and_target() -> None:
    # The spec's `{from, to}`: `from` is a Python keyword, so the body says `source` and `target`.
    move = MoveRequest.model_validate_json('{"source": "notes/a.md", "target": "notes/b.md"}')

    assert (move.source, move.target) == ("notes/a.md", "notes/b.md")
    with pytest.raises(ValidationError):
        MoveRequest.model_validate({"from": "notes/a.md", "to": "notes/b.md"})


# ---------------------------------------------------------------- responses


def test_protection_allows_both_by_default() -> None:
    assert Protection() == Protection(rename=None, delete=None)
    assert Protection(rename=REASON).delete is None


def test_library_file_round_trips_through_json() -> None:
    file = LibraryFile.model_validate(FILE)

    assert LibraryFile.model_validate_json(file.model_dump_json()) == file
    assert file.protection == Protection(rename=REASON, delete=None)
    assert file.items[2] == ExerciseItemView(
        id="past-simple-irregular/1/3", set=1, number=3, verdict=None
    )
    assert file.properties is not None
    assert file.properties["tags"] == ["verbs", "past"]


def test_library_file_without_properties_says_why() -> None:
    file = LibraryFile.model_validate(
        FILE | {"properties": None, "properties_error": "Front matter is not valid YAML."}
    )

    assert file.properties is None
    assert file.properties_error == "Front matter is not valid YAML."


@pytest.mark.parametrize("kind", ["session", "exercises", "guide", "progress", "note"])
def test_a_note_is_one_of_five_kinds(kind: str) -> None:
    assert LibraryFile.model_validate(FILE | {"kind": kind}).kind == kind


@pytest.mark.parametrize(
    ("model", "data"),
    [
        (LibraryFile, FILE | {"kind": "recipe"}),
        (ExerciseItemView, {"id": "k/1/1", "set": 1, "number": 1, "verdict": "maybe"}),
        (
            TreeEntry,
            {"path": "a.md", "kind": "link", "modified": None, "protection": {}},
        ),
    ],
    ids=["note kind", "verdict", "entry kind"],
)
def test_closed_sets_refuse_other_values(model: type[BaseModel], data: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        model.model_validate(data)


def test_the_conflict_carries_the_current_file_or_none() -> None:
    file = LibraryFile.model_validate(FILE)

    assert LibraryConflict(current=None).current is None
    conflict = LibraryConflict(current=file)
    assert LibraryConflict.model_validate_json(conflict.model_dump_json()) == conflict


def test_tree_round_trips_through_json() -> None:
    tree = LibraryTree.model_validate(
        {
            "entries": [
                {
                    "path": "sessions",
                    "kind": "folder",
                    "modified": None,
                    "protection": {"rename": REASON, "delete": REASON},
                },
                {
                    "path": "notes/Guía #2 100%?.md",
                    "kind": "file",
                    "modified": "2026-12-02T10:00:00+00:00",
                    "protection": {"rename": None, "delete": None},
                },
            ]
        }
    )

    assert LibraryTree.model_validate_json(tree.model_dump_json()) == tree
    assert [entry.kind for entry in tree.entries] == ["folder", "file"]
    assert tree.entries[1].path == "notes/Guía #2 100%?.md"


def test_search_results_round_trip_in_three_parts() -> None:
    results = SearchResults.model_validate(
        {
            "results": [
                {
                    "path": "guides/phrasal.md",
                    "title": "Phrasal verbs",
                    "name_match": False,
                    "snippets": [{"before": "Every weekday I ", "match": "get", "after": " up"}],
                }
            ]
        }
    )

    assert SearchResults.model_validate_json(results.model_dump_json()) == results
    assert results.results[0].snippets == [
        SearchSnippet(before="Every weekday I ", match="get", after=" up")
    ]


def test_dashboard_round_trips_through_json() -> None:
    dashboard = Dashboard.model_validate(DASHBOARD)

    assert Dashboard.model_validate_json(dashboard.model_dump_json()) == dashboard
    assert (dashboard.exercises.judged, dashboard.exercises.right, dashboard.exercises.to_do) == (
        2,
        1,
        1,
    )
    assert dashboard.goals[1].id is None
    assert dashboard.mistakes[1].exercises_path is None
    assert dashboard.recent[0].kind == "session"


def test_a_broken_progress_file_leaves_the_goals_empty_with_a_reason() -> None:
    dashboard = Dashboard.model_validate(
        DASHBOARD | {"goals": [], "goals_error": "progress.md: front matter is not valid YAML."}
    )

    assert dashboard.goals == []
    assert dashboard.goals_error == "progress.md: front matter is not valid YAML."


def test_move_and_trash_results() -> None:
    assert MoveResult(path="notes/b.md").path == "notes/b.md"
    assert TrashResult(trashed_to=".trash/notes/a 2.md").trashed_to == ".trash/notes/a 2.md"


def test_folder_listing_has_a_parent_except_at_the_root() -> None:
    home = FolderListing(path="/home/learner", parent="/home", folders=["Music", "notes"])
    root = FolderListing(path="/", parent=None, folders=["home", "srv"])

    assert FolderListing.model_validate_json(home.model_dump_json()) == home
    assert root.parent is None


# ---------------------------------------------------------------- audit: every path field


PATH_FIELDS: list[tuple[type[BaseModel], dict[str, object], str]] = [
    (FileWrite, {"path": "a.md", "text": "", "version": None}, "path"),
    (NewFolder, {"path": "notes"}, "path"),
    (MoveRequest, {"source": "notes/a.md", "target": "notes/b.md"}, "source"),
    (MoveRequest, {"source": "notes/a.md", "target": "notes/b.md"}, "target"),
    (CheckRequest, {"path": "exercises/a.md"}, "path"),
]


@pytest.mark.parametrize(
    ("model", "body", "field"),
    PATH_FIELDS,
    ids=[f"{model.__name__}.{field}" for model, _, field in PATH_FIELDS],
)
def test_every_path_in_a_body_is_1_to_1024_characters(
    model: type[BaseModel], body: dict[str, object], field: str
) -> None:
    # The same limit as the library's rules, so a long path is refused before any of them run.
    longest = "a" * (library.LIBRARY_PATH_MAX - 3) + ".md"

    assert getattr(model.model_validate(body | {field: longest}), field) == longest
    for bad in ("", longest + "x"):
        with pytest.raises(ValidationError):
            model.model_validate(body | {field: bad})


@pytest.mark.parametrize(
    ("model", "body"),
    [
        (FileWrite, {"path": None, "text": "", "version": None}),
        (FileWrite, {"path": "a.md", "text": None, "version": None}),
        (NewFolder, {"path": None}),
        (MoveRequest, {"source": "a.md", "target": None}),
        (CheckRequest, {"path": 5}),
    ],
    ids=["FileWrite.path", "FileWrite.text", "NewFolder.path", "MoveRequest.target", "number"],
)
def test_a_body_field_must_be_text(model: type[BaseModel], body: dict[str, object]) -> None:
    with pytest.raises(ValidationError):
        model.model_validate(body)


def test_the_limits_are_published() -> None:
    assert library.FILE_TEXT_MAX == 1_000_000
    assert library.LIBRARY_PATH_MAX == 1024
