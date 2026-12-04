"""Contracts of the hardware report, the first-run setup and the local chat models (plan Task 8):
frozen, refusing unknown fields, with the states and defaults the UI reads."""

from typing import Any

import pytest
from pydantic import BaseModel, ValidationError

from vt_contracts.local import (
    ChatRecommendation,
    EngineStatus,
    GpuInfo,
    LocalChatModel,
    LocalChatModels,
    SetupChoice,
    SetupItem,
    SetupState,
    SystemReport,
)

LUNAR_LAKE = GpuInfo(name="Intel(R) Graphics (LNL)", total_mb=23699, free_mb=15088, integrated=True)
KOKORO = SetupItem(key="kokoro", label="Kokoro", approx_mb=258, state="needed")
MEDIUM = LocalChatModel(
    key="chat-medium",
    tier="medium",
    label="Gemma 3 4B (medium)",
    alias="gemma-3-4b-it",
    approx_mb=2374,
    state="available",
)
REPORT = SystemReport(
    gpus=[LUNAR_LAKE],
    ram_total_mb=32768,
    ram_available_mb=21000,
    disk_free_mb=120_000,
    recommendation=ChatRecommendation(choice="local", tier="medium"),
    engines=[EngineStatus(engine="router", state="running")],
)
STATE = SetupState(voice_ready=False, chat_ready=False, ready=False, running=True, items=[KOKORO])

EXAMPLES: list[BaseModel] = [
    LUNAR_LAKE,
    ChatRecommendation(choice="api", tier="small"),
    REPORT,
    KOKORO,
    STATE,
    SetupChoice(chat="local", tier="large"),
    MEDIUM,
    LocalChatModels(models=[MEDIUM]),
]
IDS = [type(example).__name__ for example in EXAMPLES]


@pytest.mark.parametrize("example", EXAMPLES, ids=IDS)
def test_round_trips_through_json(example: BaseModel) -> None:
    assert type(example).model_validate_json(example.model_dump_json()) == example


@pytest.mark.parametrize("example", EXAMPLES, ids=IDS)
def test_is_frozen(example: BaseModel) -> None:
    field = next(iter(type(example).model_fields))

    with pytest.raises(ValidationError):
        setattr(example, field, getattr(example, field))


@pytest.mark.parametrize("example", EXAMPLES, ids=IDS)
def test_refuses_unknown_fields(example: BaseModel) -> None:
    with pytest.raises(ValidationError):
        type(example).model_validate({**example.model_dump(mode="json"), "extra": 1})


def test_defaults() -> None:
    assert (KOKORO.done_bytes, KOKORO.total_bytes, KOKORO.error) == (0, None, None)
    assert (MEDIUM.done_bytes, MEDIUM.total_bytes, MEDIUM.in_use_by) == (None, None, [])
    assert LocalChatModels(models=[]).last_error is None
    assert SetupChoice(chat="api").tier is None


@pytest.mark.parametrize("state", ["needed", "waiting", "downloading", "done", "failed"])
def test_setup_item_states(state: str) -> None:
    assert SetupItem.model_validate({**KOKORO.model_dump(), "state": state}).state == state


@pytest.mark.parametrize("state", ["installed", "downloading", "available"])
def test_local_chat_model_states(state: str) -> None:
    assert LocalChatModel.model_validate({**MEDIUM.model_dump(), "state": state}).state == state


@pytest.mark.parametrize(
    ("model", "fields"),
    [
        pytest.param(SetupItem, {**KOKORO.model_dump(), "state": "cancelled"}, id="item state"),
        pytest.param(
            LocalChatModel, {**MEDIUM.model_dump(), "state": "removed"}, id="chat model state"
        ),
        pytest.param(LocalChatModel, {**MEDIUM.model_dump(), "tier": "huge"}, id="tier"),
        pytest.param(LocalChatModel, {**MEDIUM.model_dump(), "in_use_by": ["chatting"]}, id="task"),
        pytest.param(ChatRecommendation, {"choice": "cloud", "tier": "small"}, id="choice"),
        pytest.param(SetupChoice, {"chat": "cloud"}, id="setup choice"),
        pytest.param(SetupChoice, {"chat": "local", "tier": "huge"}, id="setup tier"),
    ],
)
def test_refuses_what_is_not_listed(model: type[BaseModel], fields: dict[str, Any]) -> None:
    with pytest.raises(ValidationError):
        model.model_validate(fields)
