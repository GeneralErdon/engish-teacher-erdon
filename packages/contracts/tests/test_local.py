"""Contracts of the all-in-one app's local mode (spec: "The api: local mode")."""

import pytest
from pydantic import ValidationError

from vt_contracts.local import EngineStatus

FAILED = "recognition could not start (/opt/vt/engines/whisper/whisper-server): Exec format error."


def test_engine_status_round_trips_through_json() -> None:
    status = EngineStatus(engine="recognition", state="failed", message=FAILED)

    assert EngineStatus.model_validate_json(status.model_dump_json()) == status


def test_engine_status_has_no_message_unless_one_is_given() -> None:
    assert EngineStatus(engine="router", state="running").message is None


def test_engine_status_is_frozen() -> None:
    status = EngineStatus(engine="router", state="running")

    with pytest.raises(ValidationError):
        status.state = "failed"  # type: ignore[misc]


def test_engine_status_rejects_unknown_fields() -> None:
    with pytest.raises(ValidationError):
        EngineStatus.model_validate({"engine": "router", "state": "running", "pid": 4100})


@pytest.mark.parametrize("engine", ["router", "recognition"])
@pytest.mark.parametrize("state", ["stopped", "starting", "running", "failed"])
def test_engine_status_takes_the_two_engines_and_four_states(engine: str, state: str) -> None:
    status = EngineStatus.model_validate({"engine": engine, "state": state})

    assert (status.engine, status.state) == (engine, state)


@pytest.mark.parametrize(
    "fields",
    [
        {"engine": "voice", "state": "running"},  # no voice fallback is built (ruling, Task 3/5)
        {"engine": "router", "state": "crashed"},
        {"engine": "router"},
        {"state": "running"},
    ],
    ids=["voice engine", "unknown state", "no state", "no engine"],
)
def test_engine_status_refuses_anything_else(fields: dict[str, str]) -> None:
    with pytest.raises(ValidationError):
        EngineStatus.model_validate(fields)
