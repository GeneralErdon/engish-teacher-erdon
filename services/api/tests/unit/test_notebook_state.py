"""The agent's bookkeeping, `.tutor/state.json` (spec: "`.tutor/state.json`").

It is validated with a schema and carries a version. A file the agent created that is no longer
on disk moves to the deleted list, so the agent does not generate it again.
"""

import json
from datetime import date

import pytest

from vt_api.domain.notebook.state import (
    STATE_VERSION,
    CreatedFile,
    ExerciseItemRecord,
    FailedRequest,
    NotebookState,
    QueuedRequest,
    StateError,
    dump_state,
    parse_state,
    reconcile,
    was_deleted,
)

PAST_SIMPLE = CreatedFile(
    path="exercises/past-simple-irregular.md",
    kind="exercises",
    key="past-simple-irregular",
    created=date(2026, 12, 1),
)
INTERVIEWS = CreatedFile(
    path="guides/job-interviews/talking-about-experience.md",
    kind="guide",
    key="talking-about-experience",
    created=date(2026, 12, 2),
)
ARTICLES = CreatedFile(
    path="exercises/articles.md", kind="exercises", key="articles", created=date(2026, 11, 28)
)


def _item(path: str, key: str, set_number: int, number: int) -> ExerciseItemRecord:
    return ExerciseItemRecord(
        id=f"{key}/{set_number}/{number}",
        path=path,
        set=set_number,
        number=number,
        prompt="Yesterday I ____ (go) to the office.",
        answers=["went"],
    )


def _state() -> NotebookState:
    return NotebookState(
        created=[PAST_SIMPLE, INTERVIEWS],
        deleted=[ARTICLES],
        items=[
            _item(PAST_SIMPLE.path, PAST_SIMPLE.key, 1, 1),
            _item(PAST_SIMPLE.path, PAST_SIMPLE.key, 1, 2).model_copy(update={"verdict": "right"}),
            _item("exercises/phrasal-verbs.md", "phrasal-verbs", 2, 1),
        ],
        requests=[
            QueuedRequest(id="r1", text="ejercicios de phrasal verbs", source="conversation"),
            QueuedRequest(
                id="r2",
                text="a guide on «false friends»",
                source="api",
                attempts=2,
                error="The provider answered 503.",
            ),
        ],
        failed=[FailedRequest(id="r0", text="un poema", error="The answer was not valid JSON.")],
        agent_focus="Irregular past forms when telling stories.",
        agent_advice=["Before each answer, think of the verb's past form first."],
    )


def test_a_new_state_is_empty_at_the_current_version() -> None:
    state = NotebookState()

    assert STATE_VERSION == 1
    assert state.version == STATE_VERSION
    assert state.created == []
    assert state.deleted == []
    assert state.items == []
    assert state.requests == []
    assert state.failed == []
    assert state.agent_focus is None
    assert state.agent_advice is None


def test_state_round_trip_and_reconcile() -> None:
    state = _state()

    assert parse_state(dump_state(state)) == state

    existing = {INTERVIEWS.path, "exercises/phrasal-verbs.md", "sessions/2026-12-01-1530.md"}
    reconciled = reconcile(state, existing)

    assert reconciled.created == [INTERVIEWS]
    assert reconciled.deleted == [ARTICLES, PAST_SIMPLE]
    assert [item.path for item in reconciled.items] == ["exercises/phrasal-verbs.md"]
    assert was_deleted(reconciled, "exercises", PAST_SIMPLE.key)
    assert not was_deleted(reconciled, "guide", INTERVIEWS.key)

    with pytest.raises(StateError):
        parse_state("{")
    with pytest.raises(StateError):
        parse_state('{"version": 2}')


def test_dump_is_json_indented_by_two() -> None:
    text = dump_state(_state())

    assert json.loads(text)["version"] == 1
    assert text.startswith('{\n  "version": 1,\n')


def test_dump_of_an_empty_state_round_trips() -> None:
    assert parse_state(dump_state(NotebookState())) == NotebookState()


@pytest.mark.parametrize(
    "text",
    [
        "",
        "[]",
        "null",
        '"state"',
        '{"version": 1',
        '{"version": 1, "created": "exercises/a.md"}',
        '{"version": 1, "created": [{"path": "exercises/a.md", "kind": "poem", "key": "a",'
        ' "created": "2026-12-01"}]}',
        '{"version": 1, "requests": [{"id": "r1", "text": "x", "source": "email"}]}',
        '{"version": 1, "items": [{"id": "a/1/1", "path": "exercises/a.md", "set": 1,'
        ' "number": 1, "prompt": "p", "answers": ["x"], "verdict": "maybe"}]}',
    ],
)
def test_parse_state_rejects_what_the_schema_does_not_allow(text: str) -> None:
    with pytest.raises(StateError) as error:
        parse_state(text)

    assert isinstance(error.value, ValueError)


def test_reconcile_keeps_everything_when_every_file_is_there() -> None:
    state = _state()
    existing = {PAST_SIMPLE.path, INTERVIEWS.path, "exercises/phrasal-verbs.md"}

    assert reconcile(state, existing) == state


def test_reconcile_keeps_the_queue_and_the_agent_values() -> None:
    state = _state()

    reconciled = reconcile(state, set())

    assert reconciled.created == []
    assert reconciled.deleted == [ARTICLES, PAST_SIMPLE, INTERVIEWS]
    assert reconciled.items == []
    assert reconciled.requests == state.requests
    assert reconciled.failed == state.failed
    assert reconciled.agent_focus == state.agent_focus
    assert reconciled.agent_advice == state.agent_advice


def test_reconcile_is_idempotent() -> None:
    existing = {INTERVIEWS.path}
    once = reconcile(_state(), existing)

    assert reconcile(once, existing) == once


def test_was_deleted_matches_kind_and_key() -> None:
    state = reconcile(_state(), {PAST_SIMPLE.path})

    assert was_deleted(state, "guide", INTERVIEWS.key)
    assert was_deleted(state, "exercises", ARTICLES.key)
    assert not was_deleted(state, "exercises", INTERVIEWS.key)
    assert not was_deleted(state, "guide", PAST_SIMPLE.key)
    assert not was_deleted(state, "exercises", PAST_SIMPLE.key)
    assert not was_deleted(NotebookState(), "exercises", "anything")


# ---------------------------------------------------------------- audit: edge cases


@pytest.mark.parametrize("text", ["{}", '{"version": 1}', '  {"version": 1}\n\n'])
def test_parse_state_of_an_empty_object_is_a_new_state(text: str) -> None:
    assert parse_state(text) == NotebookState()


@pytest.mark.parametrize(
    "text",
    [
        '{"version": 1, "future_key": true}',
        '{"version": "1"}',
        '{"version": 0}',
        '{"version": 1, "created": [{"path": "exercises/a.md", "kind": "exercises", "key": "a",'
        ' "created": "yesterday"}]}',
    ],
    ids=["unknown-key", "version-as-text", "version-0", "bad-date"],
)
def test_parse_state_rejects_more_than_the_schema_allows(text: str) -> None:
    with pytest.raises(StateError):
        parse_state(text)


def test_dump_keeps_text_readable_and_ends_with_a_newline() -> None:
    text = dump_state(_state())

    assert "«false friends»" in text
    assert text.endswith("}\n")
    assert '"created": "2026-12-01"' in text


def test_reconcile_does_not_change_the_state_it_is_given() -> None:
    state = _state()
    snapshot = state.model_copy(deep=True)

    reconcile(state, set())

    assert state == snapshot


def test_reconcile_drops_items_of_a_missing_file_the_agent_did_not_create() -> None:
    state = _state()
    existing = {PAST_SIMPLE.path, INTERVIEWS.path}

    reconciled = reconcile(state, existing)

    assert reconciled.created == state.created
    assert reconciled.deleted == state.deleted
    assert [item.path for item in reconciled.items] == [PAST_SIMPLE.path, PAST_SIMPLE.path]
