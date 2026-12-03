"""The agent's records follow a move (spec: "Concurrency and the agent's records").

Moving a guide, or a guide category folder, rewrites its `created` records (and any exercise
items) in `state.json`, so the agent does not take it for deleted and write it again.
"""

from datetime import date
from pathlib import PurePosixPath

from vt_api.domain.library.records import moved
from vt_api.domain.notebook.state import (
    CreatedFile,
    ExerciseItemRecord,
    FailedRequest,
    NotebookState,
    QueuedRequest,
)

CREATED = date(2026, 12, 1)


def _created(path: str, kind: str = "guide") -> CreatedFile:
    return CreatedFile.model_validate(
        {"path": path, "kind": kind, "key": PurePosixPath(path).stem, "created": CREATED}
    )


def _item(path: str) -> ExerciseItemRecord:
    return ExerciseItemRecord.model_validate(
        {
            "id": f"{PurePosixPath(path).stem}/1/1",
            "path": path,
            "set": 1,
            "number": 1,
            "prompt": "Yesterday I ____ (go) to the office.",
            "answers": ["went"],
            "verdict": None,
        }
    )


def _state() -> NotebookState:
    return NotebookState(
        created=[
            _created("guides/a/x.md"),
            _created("guides/a/y.md"),
            _created("guides/ab/z.md"),  # "guides/ab" starts like "guides/a" but is not under it
            _created("exercises/past-simple.md", "exercises"),
        ],
        deleted=[_created("guides/a/old.md")],
        items=[_item("guides/a/x.md"), _item("exercises/past-simple.md")],
        requests=[QueuedRequest(id="r1", text="A guide to the past simple", source="api")],
        failed=[FailedRequest(id="r0", text="A poem", error="Material failed")],
        agent_focus="Irregular verbs",
        agent_advice=["Speak more"],
    )


def _paths(state: NotebookState) -> list[str]:
    return [created.path for created in state.created]


def test_moving_a_folder_rewrites_every_record_under_it() -> None:
    state = _state()

    result = moved(state, PurePosixPath("guides/a"), PurePosixPath("guides/b"))

    assert _paths(result) == [
        "guides/b/x.md",
        "guides/b/y.md",
        "guides/ab/z.md",
        "exercises/past-simple.md",
    ]
    assert [item.path for item in result.items] == ["guides/b/x.md", "exercises/past-simple.md"]


def test_moving_a_file_rewrites_only_that_file() -> None:
    state = _state()

    result = moved(state, PurePosixPath("guides/a/x.md"), PurePosixPath("guides/a/w.md"))

    assert _paths(result) == [
        "guides/a/w.md",
        "guides/a/y.md",
        "guides/ab/z.md",
        "exercises/past-simple.md",
    ]
    assert [item.path for item in result.items] == ["guides/a/w.md", "exercises/past-simple.md"]


def test_a_moved_record_keeps_everything_but_its_path() -> None:
    state = _state()

    result = moved(state, PurePosixPath("guides/a"), PurePosixPath("guides/b"))

    assert result.created[0] == state.created[0].model_copy(update={"path": "guides/b/x.md"})
    assert result.items[0] == state.items[0].model_copy(update={"path": "guides/b/x.md"})


def test_the_rest_of_the_records_is_untouched() -> None:
    state = _state()

    result = moved(state, PurePosixPath("guides/a"), PurePosixPath("guides/b"))

    assert result.model_copy(update={"created": state.created, "items": state.items}) == state


def test_a_move_of_something_unrecorded_changes_nothing() -> None:
    state = _state()

    assert moved(state, PurePosixPath("notes/a.md"), PurePosixPath("notes/b.md")) == state
    assert moved(state, PurePosixPath("guides/a/x"), PurePosixPath("guides/a/w")) == state


def test_the_state_it_was_given_is_not_changed() -> None:
    state = _state()
    before = state.model_copy(deep=True)

    moved(state, PurePosixPath("guides/a"), PurePosixPath("guides/b"))

    assert state == before


# ---------------------------------------------------------------- audit: nested folders


def _nested() -> NotebookState:
    return NotebookState(
        created=[
            _created("guides/a/x.md"),
            _created("guides/a/b/y.md"),
            _created("guides/a/b/c/z.md"),
            _created("guides/a/bb/w.md"),  # starts like "guides/a/b" but is not under it
            _created("guides/a b/v.md"),
        ],
        items=[_item("guides/a/b/c/z.md"), _item("guides/a/x.md")],
    )


def test_moving_a_folder_carries_every_depth_under_it() -> None:
    result = moved(_nested(), PurePosixPath("guides/a"), PurePosixPath("guides/z"))

    assert _paths(result) == [
        "guides/z/x.md",
        "guides/z/b/y.md",
        "guides/z/b/c/z.md",
        "guides/z/bb/w.md",
        "guides/a b/v.md",
    ]
    assert [item.path for item in result.items] == ["guides/z/b/c/z.md", "guides/z/x.md"]


def test_moving_a_nested_folder_leaves_its_parent_and_siblings() -> None:
    result = moved(_nested(), PurePosixPath("guides/a/b"), PurePosixPath("guides/a/d"))

    assert _paths(result) == [
        "guides/a/x.md",
        "guides/a/d/y.md",
        "guides/a/d/c/z.md",
        "guides/a/bb/w.md",
        "guides/a b/v.md",
    ]
    assert [item.path for item in result.items] == ["guides/a/d/c/z.md", "guides/a/x.md"]


def test_a_target_under_the_source_rewrites_each_record_once() -> None:
    # Each record moves by one step: rewriting again what was rewritten would nest it twice.
    result = moved(_nested(), PurePosixPath("guides/a"), PurePosixPath("guides/a/sub"))

    assert _paths(result)[:4] == [
        "guides/a/sub/x.md",
        "guides/a/sub/b/y.md",
        "guides/a/sub/b/c/z.md",
        "guides/a/sub/bb/w.md",
    ]


def test_a_target_above_the_source_rewrites_each_record_once() -> None:
    result = moved(_nested(), PurePosixPath("guides/a/b"), PurePosixPath("guides/a"))

    assert _paths(result)[:3] == ["guides/a/x.md", "guides/a/y.md", "guides/a/c/z.md"]


def test_a_move_of_names_with_spaces_accents_and_signs() -> None:
    # Review Focus 3's names.
    state = NotebookState(created=[_created("guides/Guía #2 100%?/a b.md")])

    result = moved(state, PurePosixPath("guides/Guía #2 100%?"), PurePosixPath("guides/Guía 3"))

    assert _paths(result) == ["guides/Guía 3/a b.md"]


def test_a_file_move_does_not_touch_a_folder_of_the_same_stem() -> None:
    state = NotebookState(created=[_created("guides/a.md"), _created("guides/a/x.md")])

    result = moved(state, PurePosixPath("guides/a.md"), PurePosixPath("guides/b.md"))

    assert _paths(result) == ["guides/b.md", "guides/a/x.md"]
