"""Settings → Language model → Local models (spec: "Settings in the all-in-one app"; Goal 6; plan
Task 8 and its rulings): the three chat tiers with their size and state, downloaded and
uninstalled one by one through the one models folder.

- A download runs in the background; its bytes show while it runs; the engines are told once it
  is in (`models_changed`, so the router's preset lists it).
- Another download running anywhere (the first-run queue, Settings → Voice) refuses a new one
  (409, Task 8 ruling). A failure shows in `last_error`.
- Cancel is the learner's: the partial file goes.
- Uninstall removes the file and tells the engines; it is refused (409) while a task uses the
  model on "This computer", and the list says which tasks do (`in_use_by`).

Real `LlmService` over in-memory settings; fakes for the folder and the supervisor
(`local_fakes.py`).
"""

import asyncio
from collections.abc import AsyncIterator, Awaitable
from typing import Protocol, cast, runtime_checkable

import pytest
from local_fakes import (
    CHAT,
    KOKORO,
    SMALL_Q8,
    FakeFiles,
    FakeSupervisor,
    eventually,
    local_llm,
    save_api_for_the_conversation,
    total_bytes,
    turns,
)

from vt_api.domain.local_models import LOCAL_CHAT
from vt_api.domain.speech import SpeechSettingsError
from vt_api.services.engines import EngineSupervisor
from vt_api.services.llm import LlmService
from vt_api.services.local_models import LocalModelsService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, TaskInput
from vt_contracts.local import LocalChatModel, LocalChatModels

THIS_COMPUTER = ENVIRONMENT_PROVIDER_ID
SMALL, MEDIUM, LARGE = CHAT["small"], CHAT["medium"], CHAT["large"]


@runtime_checkable
class Refusal(Protocol):
    """A service's refusal: the HTTP status its route answers with, and a message for the
    learner (as `SpeechSettingsError` carries)."""

    status: int
    message: str


async def refusal(call: Awaitable[object]) -> Refusal:
    with pytest.raises(Exception, match=r"\w") as raised:
        await call
    error = raised.value
    assert isinstance(error, Refusal), f"{error!r} carries no status and message"
    return error


def row(view: LocalChatModels, key: str) -> LocalChatModel:
    return next(model for model in view.models if model.key == key)


@pytest.fixture
def log() -> list[str]:
    return []


@pytest.fixture
def files(log: list[str]) -> FakeFiles:
    return FakeFiles(log)


@pytest.fixture
def supervisor(log: list[str]) -> FakeSupervisor:
    return FakeSupervisor(log)


@pytest.fixture
def llm() -> LlmService:
    return local_llm()


@pytest.fixture
async def local_models(
    files: FakeFiles, supervisor: FakeSupervisor, llm: LlmService
) -> AsyncIterator[LocalModelsService]:
    service = LocalModelsService(
        files=files, llm=llm, supervisor=cast(EngineSupervisor, supervisor)
    )
    yield service
    files.release_all()
    await eventually(lambda: files.downloading is None and supervisor.settled)


async def test_local_models_view_lists_the_three_tiers(
    local_models: LocalModelsService, files: FakeFiles
) -> None:
    files.models |= {SMALL_Q8, KOKORO, LARGE.model_id}  # the voice is not a chat model

    view = await local_models.view()

    assert [(m.key, m.tier, m.label, m.alias, m.approx_mb) for m in view.models] == [
        (entry.key, entry.tier, entry.label, entry.alias, entry.approx_mb) for entry in LOCAL_CHAT
    ]
    assert [m.state for m in view.models] == ["available", "available", "installed"]
    assert all(m.done_bytes is None and m.total_bytes is None for m in view.models)
    assert view.last_error is None


async def test_local_models_view_says_which_tasks_use_each(
    local_models: LocalModelsService, llm: LlmService
) -> None:
    """ "This computer" serves the conversation on the medium tier until the learner picks another
    (the environment's model); corrections can be given their own."""
    await llm.assign_task("corrections", TaskInput(provider_id=THIS_COMPUTER, model=SMALL.alias))

    view = await local_models.view()

    assert row(view, SMALL.key).in_use_by == ["corrections"]
    assert "conversation" in row(view, MEDIUM.key).in_use_by
    assert "corrections" not in row(view, MEDIUM.key).in_use_by
    assert row(view, LARGE.key).in_use_by == []


async def test_local_models_view_download_cancel_uninstall(
    local_models: LocalModelsService,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    log: list[str],
) -> None:
    files.hold = True

    # Download: in the background, with its bytes while it runs.
    await local_models.download(LARGE.key)
    assert await files.at_gate() == LARGE.model_id
    running = row(await local_models.view(), LARGE.key)
    assert running.state == "downloading"
    assert (running.done_bytes, running.total_bytes) == (
        total_bytes(LARGE.model_id) // 2,
        total_bytes(LARGE.model_id),
    )
    assert supervisor.entered == 0
    files.release()
    await eventually(lambda: "models_changed" in log)

    installed = row(await local_models.view(), LARGE.key)
    assert installed.state == "installed"
    assert log == [f"download {LARGE.model_id}", f"done {LARGE.model_id}", "models_changed"]

    # Cancel: the learner's, through the folder, so the partial file goes.
    await local_models.download(SMALL.key)
    assert await files.at_gate() == SMALL.model_id
    await local_models.cancel(SMALL.key)
    assert files.cancels == 1
    assert SMALL.model_id not in files.partial
    await turns()
    assert files.downloading is None
    assert row(await local_models.view(), SMALL.key).state == "available"

    # Uninstall: the file goes, then the engines are told.
    log.clear()
    await local_models.uninstall(LARGE.key)

    assert files.deleted == [LARGE.model_id]
    assert log == [f"delete {LARGE.model_id}", "models_changed"]
    assert row(await local_models.view(), LARGE.key).state == "available"


async def test_local_models_download_of_an_unknown_model_is_404(
    local_models: LocalModelsService, files: FakeFiles
) -> None:
    refused = await refusal(local_models.download("chat-huge"))

    assert refused.status == 404
    assert files.downloads == []


async def test_local_models_download_while_another_runs_is_409(
    local_models: LocalModelsService, files: FakeFiles
) -> None:
    """The first-run queue or Settings → Voice is downloading through the same folder."""
    files.hold = True
    other = asyncio.create_task(files.download(KOKORO))
    assert await files.at_gate() == KOKORO

    refused = await refusal(local_models.download(SMALL.key))

    assert refused.status == 409
    assert refused.message
    assert files.downloads == [KOKORO]
    files.release()
    await other


async def test_local_models_a_second_download_while_one_runs_is_409(
    local_models: LocalModelsService, files: FakeFiles
) -> None:
    files.hold = True
    await local_models.download(SMALL.key)
    assert await files.at_gate() == SMALL.model_id

    refused = await refusal(local_models.download(LARGE.key))

    assert refused.status == 409
    assert files.downloads == [SMALL.model_id]
    files.release()


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(
            SpeechSettingsError(
                507,
                f"Not enough disk space to download {LARGE.model_id}: it needs 7659 MB and 900"
                " MB are free.",
            ),
            id="no disk space",
        ),
        pytest.param(
            SpeechSettingsError(502, f"Downloading {LARGE.model_id} failed: Connection reset"),
            id="the network",
        ),
    ],
)
async def test_local_models_a_failed_download_shows_its_error(
    local_models: LocalModelsService,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    error: SpeechSettingsError,
) -> None:
    """The folder refuses a download that does not fit (507) once it knows the size, in the
    background: the list shows why, and the model stays available to try again."""
    files.fail[LARGE.model_id] = error

    await local_models.download(LARGE.key)
    await eventually(lambda: files.downloading is None and LARGE.model_id in files.downloads)
    await turns()

    view = await local_models.view()
    assert view.last_error == error.message
    assert row(view, LARGE.key).state == "available"

    # Trying again clears the error.
    await local_models.download(LARGE.key)
    await eventually(lambda: LARGE.model_id in files.models)
    await eventually(lambda: supervisor.completed >= 1)
    view = await local_models.view()
    assert view.last_error is None
    assert row(view, LARGE.key).state == "installed"


async def test_uninstall_in_use_is_409(
    local_models: LocalModelsService,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    llm: LlmService,
) -> None:
    """The conversation runs on the medium tier: removing it would leave the learner without a
    tutor. Once the conversation is on an API, it can go."""
    files.models.add(MEDIUM.model_id)

    refused = await refusal(local_models.uninstall(MEDIUM.key))

    assert refused.status == 409
    assert "in use" in refused.message.lower()
    assert files.deleted == []
    assert supervisor.entered == 0
    assert MEDIUM.model_id in files.models

    await save_api_for_the_conversation(llm)
    assert row(await local_models.view(), MEDIUM.key).in_use_by == []
    await local_models.uninstall(MEDIUM.key)

    assert files.deleted == [MEDIUM.model_id]
    assert supervisor.completed == 1


async def test_uninstall_of_a_model_another_task_uses_is_409(
    local_models: LocalModelsService, files: FakeFiles, llm: LlmService
) -> None:
    files.models.add(SMALL.model_id)
    await llm.assign_task("notes", TaskInput(provider_id=THIS_COMPUTER, model=SMALL.alias))

    refused = await refusal(local_models.uninstall(SMALL.key))

    assert refused.status == 409
    assert files.deleted == []


async def test_uninstall_of_an_unknown_model_is_404(
    local_models: LocalModelsService, files: FakeFiles
) -> None:
    refused = await refusal(local_models.uninstall("chat-huge"))

    assert refused.status == 404
    assert files.deleted == []
