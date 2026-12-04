"""The first-run setup (spec: "Setup state", "Downloads", "The first-run screen"; plan Task 8 and
its rulings; anti-goal: "The first run strands the learner").

The state is derived, never stored:
- **voice ready:** the selected whisper.cpp recognition file and Kokoro (its whole repository)
  are in the models folder;
- **chat ready:** the conversation task resolves to "This computer" (the environment provider)
  and its model's file is there, or it resolves to a saved provider (its Test passed in the UI;
  nothing about it is stored);
- **ready:** both.

`start` queues what is missing, one model at a time: the recognition default, Kokoro, then (for
"On this computer") the chat tier. After each download the engines are told (`models_changed`,
shielded from a cancel, Task 5→8 ruling); a failed one stops the queue with its error, keeping
its partial file for the next start to resume. Once the tier is in, the conversation runs on it,
on "This computer". `cancel` is the learner's Cancel: the running download stops and its partial
file goes. Every download goes through the one models folder: a start is refused (409) while any
download runs, and (507) before any download when the missing models do not fit on the disk.

Real `LlmService` and `SpeechService` (local mode) over in-memory settings; fakes for the models
folder, the engine supervisor and the hardware probe (`local_fakes.py`).
"""

import asyncio
from collections.abc import AsyncIterator, Awaitable
from pathlib import Path
from typing import Protocol, cast, runtime_checkable

import pytest
from local_fakes import (
    BASE_Q8,
    CHAT,
    KOKORO,
    KOKORO_KEY,
    LOCAL_SPEECH_DEFAULTS,
    POLL_S,
    POLLS,
    SMALL_Q8,
    SMALL_Q8_KEY,
    FakeFiles,
    FakeProbe,
    FakeSupervisor,
    MemorySpeechRepository,
    eventually,
    local_llm,
    local_speech,
    save_api_for_the_conversation,
    task_on,
    total_bytes,
    turns,
)

from vt_api.domain.speech import LOCAL_VOICE, CatalogEntry, SpeechSettingsError, entry
from vt_api.services.engines import EngineSupervisor
from vt_api.services.llm import LlmService
from vt_api.services.setup import SetupBusy, SetupService
from vt_api.services.system import SystemService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, TaskInput
from vt_contracts.local import LocalTier, SetupChoice, SetupItem, SetupState

THIS_COMPUTER = ENVIRONMENT_PROVIDER_ID
"""In local mode the environment provider is "This computer"."""


def _catalog_entry(key: str) -> CatalogEntry:
    found = entry(key)
    assert found is not None
    return found


SMALL_Q8_ENTRY = _catalog_entry(SMALL_Q8_KEY)
VOICE_KEYS = [SMALL_Q8_KEY, KOKORO_KEY]


def local(tier: LocalTier) -> SetupChoice:
    return SetupChoice(chat="local", tier=tier)


AN_API = SetupChoice(chat="api")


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


async def settled(setup: SetupService) -> SetupState:
    """The state once the queue no longer runs."""
    for _ in range(POLLS):
        state = await setup.state()
        if not state.running:
            return state
        await asyncio.sleep(POLL_S)
    pytest.fail("the queue never stopped")


def keys(state: SetupState) -> list[str]:
    return [item.key for item in state.items]


def states(state: SetupState) -> list[tuple[str, str]]:
    return [(item.key, item.state) for item in state.items]


def item(state: SetupState, key: str) -> SetupItem:
    return next(i for i in state.items if i.key == key)


def router(supervisor: FakeSupervisor) -> str:
    """The router's state now (read anew: a restart changes it)."""
    return supervisor.router


# ---------------------------------------------------------------- fixtures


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
def probe() -> FakeProbe:
    return FakeProbe(disk_free_mb=100_000)


@pytest.fixture
def llm() -> LlmService:
    return local_llm()


@pytest.fixture
def speech_settings() -> MemorySpeechRepository:
    return MemorySpeechRepository()


@pytest.fixture
async def setup(
    tmp_path: Path,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    probe: FakeProbe,
    llm: LlmService,
    speech_settings: MemorySpeechRepository,
) -> AsyncIterator[SetupService]:
    engines = cast(EngineSupervisor, supervisor)
    service = SetupService(
        files=files,
        llm=llm,
        speech=local_speech(files, speech_settings),
        supervisor=engines,
        system=SystemService(probe=probe, supervisor=engines, models_dir=tmp_path / "models"),
    )
    yield service
    supervisor.release()
    files.release_all()
    await service.aclose()
    await eventually(lambda: supervisor.settled and files.downloading is None)


# ---------------------------------------------------------------- the state


async def test_setup_state_on_a_fresh_folder(
    setup: SetupService, supervisor: FakeSupervisor
) -> None:
    """Nothing downloaded: the voice models are needed. The chat model is not chosen yet, so
    nothing is listed for it, and the conversation (on "This computer", the medium tier's alias
    until the learner picks) has no file: not ready."""
    state = await setup.state()

    assert (state.voice_ready, state.chat_ready, state.ready, state.running) == (
        False,
        False,
        False,
        False,
    )
    assert states(state) == [(SMALL_Q8_KEY, "needed"), (KOKORO_KEY, "needed")]
    assert [i.approx_mb for i in state.items] == [SMALL_Q8_ENTRY.approx_mb, LOCAL_VOICE.approx_mb]
    assert all(i.label for i in state.items)
    assert supervisor.entered == 0


@pytest.mark.parametrize(
    "tier",
    [
        pytest.param(None, id="the environment's own model (medium)"),
        pytest.param("small", id="a tier assigned to This computer"),
        pytest.param("large", id="another tier assigned to This computer"),
    ],
)
async def test_setup_state_ready_on_this_computer(
    setup: SetupService, files: FakeFiles, llm: LlmService, tier: LocalTier | None
) -> None:
    """A relaunch after the first run: derived from the folder and the settings, so an offline
    start never goes back to the first-run screen."""
    chat = CHAT[tier or "medium"]
    files.models |= {SMALL_Q8, KOKORO, chat.model_id}
    if tier is not None:
        await llm.assign_task(
            "conversation", TaskInput(provider_id=THIS_COMPUTER, model=chat.alias)
        )

    state = await setup.state()

    assert (state.voice_ready, state.chat_ready, state.ready, state.running) == (
        True,
        True,
        True,
        False,
    )
    assert all(i.state != "needed" for i in state.items)


async def test_setup_state_this_computer_without_its_file_is_not_chat_ready(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    """Another tier's file does not count: the one the conversation names must be there."""
    files.models |= {SMALL_Q8, KOKORO, CHAT["large"].model_id}
    await llm.assign_task(
        "conversation", TaskInput(provider_id=THIS_COMPUTER, model=CHAT["small"].alias)
    )

    state = await setup.state()

    assert (state.voice_ready, state.chat_ready, state.ready) == (True, False, False)


async def test_setup_state_a_saved_api_provider_is_chat_ready_without_any_chat_file(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    await save_api_for_the_conversation(llm)

    before_voice = await setup.state()
    files.models |= {SMALL_Q8, KOKORO}
    after_voice = await setup.state()

    assert (before_voice.voice_ready, before_voice.chat_ready, before_voice.ready) == (
        False,
        True,
        False,
    )
    assert (after_voice.voice_ready, after_voice.chat_ready, after_voice.ready) == (
        True,
        True,
        True,
    )


@pytest.mark.parametrize(
    ("present", "voice_ready"),
    [
        pytest.param({SMALL_Q8}, False, id="no Kokoro"),
        pytest.param({KOKORO}, False, id="no recognition file"),
        pytest.param({SMALL_Q8, KOKORO}, True, id="both"),
    ],
)
async def test_setup_state_voice_needs_both_models(
    setup: SetupService, files: FakeFiles, present: set[str], voice_ready: bool
) -> None:
    files.models |= present

    state = await setup.state()

    assert state.voice_ready is voice_ready
    assert [i.key for i in state.items if i.state == "needed"] == [
        key
        for key, model in ((SMALL_Q8_KEY, SMALL_Q8), (KOKORO_KEY, KOKORO))
        if model not in present
    ]


async def test_setup_state_voice_follows_the_selected_recognition_model(
    setup: SetupService, files: FakeFiles, speech_settings: MemorySpeechRepository
) -> None:
    """The learner chose base.en q8 in Settings → Voice: its file and Kokoro make the voice
    ready, without the default's."""
    speech_settings.saved = LOCAL_SPEECH_DEFAULTS.model_copy(update={"stt_gpu_model": BASE_Q8})
    files.models |= {BASE_Q8, KOKORO}

    state = await setup.state()

    assert state.voice_ready


# ---------------------------------------------------------------- starting


async def test_setup_start_local(
    setup: SetupService,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    llm: LlmService,
    log: list[str],
) -> None:
    files.hold = True
    small = CHAT["small"]
    queue = [SMALL_Q8_KEY, KOKORO_KEY, small.key]

    started = await setup.start(local("small"))

    assert started.running
    assert keys(started) == queue
    assert (started.voice_ready, started.chat_ready, started.ready) == (False, False, False)

    for index, model_id in enumerate([SMALL_Q8, KOKORO, small.model_id]):
        assert await files.at_gate() == model_id
        state = await setup.state()
        assert state.running
        assert states(state) == [
            (key, "done" if i < index else "downloading" if i == index else "waiting")
            for i, key in enumerate(queue)
        ]
        downloading = state.items[index]
        assert (downloading.done_bytes, downloading.total_bytes) == (
            total_bytes(model_id) // 2,
            total_bytes(model_id),
        )
        # The conversation moves to the tier only once its file is in.
        assert await task_on(llm) == (THIS_COMPUTER, CHAT["medium"].alias)
        files.release()

    state = await settled(setup)

    assert states(state) == [(key, "done") for key in queue]
    assert all(i.error is None for i in state.items)
    assert (state.voice_ready, state.chat_ready, state.ready, state.running) == (
        True,
        True,
        True,
        False,
    )
    assert await task_on(llm) == (THIS_COMPUTER, small.alias)
    # One model at a time, and the engines told after each, before the next begins.
    assert log == [
        f"download {SMALL_Q8}",
        f"done {SMALL_Q8}",
        "models_changed",
        f"download {KOKORO}",
        f"done {KOKORO}",
        "models_changed",
        f"download {small.model_id}",
        f"done {small.model_id}",
        "models_changed",
    ]
    assert supervisor.router == "running"


async def test_setup_start_local_skips_what_is_there(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    """Kokoro was downloaded by an earlier run: only the rest is queued."""
    files.models.add(KOKORO)
    large = CHAT["large"]

    started = await setup.start(local("large"))
    state = await settled(setup)

    assert keys(started) == [SMALL_Q8_KEY, large.key]
    assert files.downloads == [SMALL_Q8, large.model_id]
    assert state.ready
    assert await task_on(llm) == (THIS_COMPUTER, large.alias)


async def test_setup_start_local_with_everything_there_only_assigns_the_conversation(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    large = CHAT["large"]
    files.models |= {SMALL_Q8, KOKORO, large.model_id}

    await setup.start(local("large"))
    state = await settled(setup)

    assert files.downloads == []
    assert state.ready
    assert await task_on(llm) == (THIS_COMPUTER, large.alias)


async def test_setup_start_local_moves_the_conversation_off_a_saved_api(
    setup: SetupService, llm: LlmService
) -> None:
    """The learner first tried "An API", then chose "On this computer"."""
    await save_api_for_the_conversation(llm)

    await setup.start(local("small"))
    state = await settled(setup)

    assert state.ready
    assert await task_on(llm) == (THIS_COMPUTER, CHAT["small"].alias)


async def test_setup_start_api_downloads_only_voice(
    setup: SetupService, files: FakeFiles, llm: LlmService, log: list[str]
) -> None:
    """The UI saved the provider and gave it the conversation (its Test passed) before Start."""
    provider_id = await save_api_for_the_conversation(llm)

    started = await setup.start(AN_API)
    state = await settled(setup)

    assert keys(started) == VOICE_KEYS
    assert states(state) == [(SMALL_Q8_KEY, "done"), (KOKORO_KEY, "done")]
    assert files.downloads == [SMALL_Q8, KOKORO]
    assert (state.voice_ready, state.chat_ready, state.ready) == (True, True, True)
    assert await task_on(llm) == (provider_id, "claude-opus-5-5")
    assert log == [
        f"download {SMALL_Q8}",
        f"done {SMALL_Q8}",
        "models_changed",
        f"download {KOKORO}",
        f"done {KOKORO}",
        "models_changed",
    ]


async def test_setup_refuses_a_second_start(setup: SetupService, files: FakeFiles) -> None:
    files.hold = True
    await setup.start(local("small"))
    assert await files.at_gate() == SMALL_Q8

    with pytest.raises(SetupBusy):
        await setup.start(local("small"))
    with pytest.raises(SetupBusy):
        await setup.start(AN_API)

    assert files.downloads == [SMALL_Q8]
    assert (await setup.state()).running


async def test_setup_refuses_to_start_while_another_download_runs(
    setup: SetupService, files: FakeFiles
) -> None:
    """Settings → Voice or Local models is downloading through the same folder (Task 8 ruling)."""
    files.hold = True
    other = asyncio.create_task(files.download(CHAT["large"].model_id))
    assert await files.at_gate() == CHAT["large"].model_id

    with pytest.raises(SetupBusy):
        await setup.start(local("small"))

    assert files.downloads == [CHAT["large"].model_id]
    assert not (await setup.state()).running
    files.release()
    await other


@pytest.mark.parametrize(
    ("present", "choice", "free_mb"),
    [
        # 264 + 258 + 2374 MB, plus 10 %: about 3186 MB.
        pytest.param(set(), local("medium"), 1000, id="nothing fits in 1000 MB"),
        pytest.param(set(), local("medium"), 2700, id="all three need more than 2700 MB"),
        pytest.param({SMALL_Q8}, local("large"), 7000, id="Kokoro and the large tier need more"),
        # The voice alone needs about 574 MB: 522 MB, plus 10 % to spare.
        pytest.param(set(), AN_API, 400, id="the voice does not fit in 400 MB"),
        pytest.param(set(), AN_API, 560, id="the voice without its 10 % to spare"),
    ],
)
async def test_setup_refuses_what_does_not_fit(
    setup: SetupService,
    files: FakeFiles,
    probe: FakeProbe,
    present: set[str],
    choice: SetupChoice,
    free_mb: int,
) -> None:
    """Spec: "A download that cannot fit on the disk is refused before it starts (507)": the
    missing models together, with 10 % to spare."""
    files.models |= present
    probe.free_mb = free_mb

    refused = await refusal(setup.start(choice))

    assert refused.status == 507
    assert "disk" in refused.message.lower()
    assert files.downloads == []
    assert not (await setup.state()).running
    assert probe.disk_paths  # the models folder was asked about


@pytest.mark.parametrize(
    ("present", "choice", "free_mb"),
    [
        pytest.param(set(), local("medium"), 100_000, id="all three fit"),
        # Only what is missing counts: the medium tier alone needs about 2611 MB.
        pytest.param({SMALL_Q8, KOKORO}, local("medium"), 2700, id="the tier alone fits"),
        pytest.param(set(), AN_API, 1000, id="the voice fits in 1000 MB"),
    ],
)
async def test_setup_starts_what_fits(
    setup: SetupService,
    files: FakeFiles,
    probe: FakeProbe,
    present: set[str],
    choice: SetupChoice,
    free_mb: int,
) -> None:
    files.models |= present
    probe.free_mb = free_mb

    await setup.start(choice)
    state = await settled(setup)

    assert files.downloads
    assert state.voice_ready
    assert all(i.state == "done" for i in state.items)


async def test_setup_try_again_after_a_full_disk_asks_room_only_for_what_is_left(
    setup: SetupService, files: FakeFiles, probe: FakeProbe
) -> None:
    """Final review (Review Focus 4): the large tier filled the disk partway, and its partial
    file is kept. The learner frees some room, not the whole model's 7.7 GB again, and taps
    "Try again": the queue starts, and the download continues (its own check, in the models
    folder, asks room for its missing bytes only)."""
    large = CHAT["large"]
    files.models |= {SMALL_Q8, KOKORO}
    files.fail[large.model_id] = SpeechSettingsError(
        507,
        f"Not enough disk space to finish {large.model_id}: free some space, then try again"
        " to continue it.",
    )
    await setup.start(local("large"))
    failed = await settled(setup)
    assert item(failed, large.key).state == "failed"
    assert large.model_id in files.partial
    probe.free_mb = 1000  # room for the rest of it, far from the 7658 MB of the whole

    await setup.start(local("large"))
    state = await settled(setup)

    assert files.downloads == [large.model_id, large.model_id]
    assert item(state, large.key).state == "done"
    assert state.ready


@pytest.mark.parametrize(
    ("partial", "free_mb"),
    [
        # Each download checks its own missing bytes: nothing is left to check up front.
        pytest.param({KOKORO, CHAT["large"].model_id}, 0, id="every missing model is partial"),
        # Kokoro alone: 258 MB, plus 10 %: about 284 MB. The large tier's partial is left out.
        pytest.param({CHAT["large"].model_id}, 300, id="the rest fits beside a partial"),
    ],
)
async def test_setup_leaves_kept_partials_out_of_the_space_check(
    setup: SetupService, files: FakeFiles, probe: FakeProbe, partial: set[str], free_mb: int
) -> None:
    files.models.add(SMALL_Q8)
    files.partial |= partial
    probe.free_mb = free_mb

    await setup.start(local("large"))
    state = await settled(setup)

    assert files.downloads == [KOKORO, CHAT["large"].model_id]
    assert state.ready


@pytest.mark.parametrize(
    ("present", "partial", "free_mb", "needed_mb"),
    [
        # Kokoro has no partial: it still counts; the large tier's partial does not.
        pytest.param(
            {SMALL_Q8},
            {CHAT["large"].model_id},
            250,
            284,
            id="what has no partial still counts",
        ),
        # A partial of another tier says nothing of the large one's: 6962 MB, plus 10 %.
        pytest.param(
            {SMALL_Q8, KOKORO},
            {CHAT["medium"].model_id},
            1000,
            7658,
            id="another model's partial",
        ),
    ],
)
async def test_setup_still_refuses_what_has_no_partial_and_does_not_fit(
    setup: SetupService,
    files: FakeFiles,
    probe: FakeProbe,
    present: set[str],
    partial: set[str],
    free_mb: int,
    needed_mb: int,
) -> None:
    files.models |= present
    files.partial |= partial
    probe.free_mb = free_mb

    refused = await refusal(setup.start(local("large")))

    assert refused.status == 507
    assert f"about {needed_mb} MB" in refused.message
    assert files.downloads == []
    assert not (await setup.state()).running


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(
            SpeechSettingsError(502, f"Downloading {KOKORO} failed: Connection reset by peer"),
            id="the network",
        ),
        pytest.param(
            SpeechSettingsError(
                507,
                f"Not enough disk space to finish {KOKORO}: free some space, then try again"
                " to continue it.",
            ),
            id="the disk filled up meanwhile (Review Focus 4)",
        ),
        pytest.param(PermissionError(13, "Permission denied"), id="something unexpected"),
    ],
)
async def test_setup_failed_item_stops_the_queue_and_a_new_start_resumes(
    setup: SetupService,
    files: FakeFiles,
    supervisor: FakeSupervisor,
    llm: LlmService,
    error: Exception,
) -> None:
    """Anti-goal: a failed download ends on a clear message and a way forward ("Try again"),
    never on a spinner."""
    small = CHAT["small"]
    files.fail[KOKORO] = error

    await setup.start(local("small"))
    failed = await settled(setup)

    assert files.downloads == [SMALL_Q8, KOKORO]  # the chat tier never started
    assert item(failed, SMALL_Q8_KEY).state == "done"
    kokoro = item(failed, KOKORO_KEY)
    assert kokoro.state == "failed"
    assert kokoro.error
    if isinstance(error, SpeechSettingsError):
        assert kokoro.error == error.message
    assert item(failed, small.key).state not in ("downloading", "done")
    assert not failed.ready
    assert await task_on(llm) == (THIS_COMPUTER, CHAT["medium"].alias)  # not moved
    # Kept to resume from: only the learner's Cancel removes a partial file.
    assert KOKORO in files.partial
    assert files.cancels == 0
    assert files.deleted == []
    assert supervisor.completed >= 1  # after the recognition model

    await setup.start(local("small"))
    resumed = await settled(setup)

    assert files.downloads == [SMALL_Q8, KOKORO, KOKORO, small.model_id]
    assert states(resumed)[-2:] == [(KOKORO_KEY, "done"), (small.key, "done")]
    assert all(i.error is None for i in resumed.items)
    assert resumed.ready
    assert await task_on(llm) == (THIS_COMPUTER, small.alias)


async def test_setup_failed_chat_tier_leaves_the_conversation_where_it_was(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    large = CHAT["large"]
    files.fail[large.model_id] = SpeechSettingsError(502, "Hugging Face is unavailable.")

    await setup.start(local("large"))
    state = await settled(setup)

    assert item(state, large.key).state == "failed"
    assert (state.voice_ready, state.chat_ready, state.ready) == (True, False, False)
    assert await task_on(llm) == (THIS_COMPUTER, CHAT["medium"].alias)


# ---------------------------------------------------------------- cancelling


async def test_setup_cancel_stops_the_queue_and_start_begins_again(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    files.hold = True
    small = CHAT["small"]
    await setup.start(local("small"))
    assert await files.at_gate() == SMALL_Q8
    files.release()
    assert await files.at_gate() == KOKORO

    cancelled = await setup.cancel()

    assert not cancelled.running
    assert files.cancels == 1  # the learner's Cancel: through the folder, its partial removed
    assert KOKORO not in files.partial
    await turns()
    assert files.downloading is None
    assert files.downloads == [SMALL_Q8, KOKORO]
    assert all(i.state not in ("downloading", "waiting") for i in cancelled.items)
    assert KOKORO_KEY not in [i.key for i in cancelled.items if i.state == "done"]
    assert not (await setup.state()).running
    assert await task_on(llm) == (THIS_COMPUTER, CHAT["medium"].alias)

    # The screen stays usable: Start begins again, from what is still missing.
    started = await setup.start(local("small"))
    assert started.running
    assert await files.at_gate() == KOKORO
    files.release()
    assert await files.at_gate() == small.model_id
    files.release()
    state = await settled(setup)

    assert files.downloads == [SMALL_Q8, KOKORO, KOKORO, small.model_id]
    assert state.ready


async def test_setup_cancel_with_nothing_running(setup: SetupService, files: FakeFiles) -> None:
    state = await setup.cancel()

    assert not state.running
    assert files.cancels == 0
    assert states(state) == [(SMALL_Q8_KEY, "needed"), (KOKORO_KEY, "needed")]


async def test_setup_cancel_never_leaves_the_router_stopped(
    setup: SetupService, files: FakeFiles, supervisor: FakeSupervisor
) -> None:
    """A cancel landing while the engines restart for a new model (Task 5→8 ruling): the restart
    finishes, the router runs again, and the queue still stops."""
    files.hold = True
    supervisor.hold = True
    await setup.start(local("small"))
    assert await files.at_gate() == SMALL_Q8
    files.release()
    await eventually(lambda: supervisor.entered == 1)
    assert router(supervisor) == "stopped"  # mid-restart

    cancelling = asyncio.create_task(setup.cancel())
    await turns()
    supervisor.release()
    async with asyncio.timeout(5):
        state = await cancelling

    await eventually(lambda: supervisor.settled)
    assert supervisor.interrupted == 0
    assert supervisor.completed == 1
    assert router(supervisor) == "running"
    assert not state.running
    await turns()
    assert files.downloads == [SMALL_Q8]  # nothing after the cancel
    assert not (await setup.state()).running


async def test_setup_aclose_keeps_the_partial_file_to_resume(
    tmp_path: Path, files: FakeFiles, supervisor: FakeSupervisor, probe: FakeProbe
) -> None:
    """Closing the app is not the learner's Cancel: the download stops, and its partial file
    stays for the next launch to continue (Goal 7; Task 6 ruling)."""
    files.hold = True
    engines = cast(EngineSupervisor, supervisor)
    setup = SetupService(
        files=files,
        llm=local_llm(),
        speech=local_speech(files),
        supervisor=engines,
        system=SystemService(probe=probe, supervisor=engines, models_dir=tmp_path),
    )
    await setup.start(local("small"))
    assert await files.at_gate() == SMALL_Q8

    async with asyncio.timeout(5):
        await setup.aclose()

    assert files.downloading is None
    assert files.interrupted == [SMALL_Q8]
    assert files.cancels == 0
    assert SMALL_Q8 in files.partial
    await turns()
    assert files.downloads == [SMALL_Q8]


# ---------------------------------------------------------------- audit


async def test_setup_a_failed_item_leaves_nothing_waiting(
    setup: SetupService, files: FakeFiles
) -> None:
    """Once the queue has stopped on a failure, nothing is queued any more: the models after the
    failed one are needed, as after a cancel, not "waiting" for a queue that is gone."""
    files.fail[SMALL_Q8] = SpeechSettingsError(502, "Hugging Face is unavailable.")

    await setup.start(local("small"))
    state = await settled(setup)

    assert states(state) == [
        (SMALL_Q8_KEY, "failed"),
        (KOKORO_KEY, "needed"),
        (CHAT["small"].key, "needed"),
    ]
    assert files.downloads == [SMALL_Q8]


async def test_setup_two_starts_at_once_one_is_refused(
    setup: SetupService, files: FakeFiles
) -> None:
    """Two clicks on Start, or two windows: one queue, each model downloaded once."""
    files.hold = True

    outcomes = await asyncio.gather(
        setup.start(local("small")), setup.start(local("large")), return_exceptions=True
    )

    started = [o for o in outcomes if isinstance(o, SetupState)]
    refused = [o for o in outcomes if isinstance(o, SetupBusy)]
    assert (len(started), len(refused)) == (1, 1), outcomes
    assert await files.at_gate() == SMALL_Q8
    files.release_all()
    state = await settled(setup)
    assert state.ready
    assert len(files.downloads) == len(set(files.downloads)) == 3


async def test_setup_start_once_ready_downloads_nothing(
    setup: SetupService, files: FakeFiles, llm: LlmService
) -> None:
    """The first-run screen shown again by mistake: Start changes nothing it does not need to."""
    medium = CHAT["medium"]
    files.models |= {SMALL_Q8, KOKORO, medium.model_id}

    await setup.start(local("medium"))
    state = await settled(setup)

    assert files.downloads == []
    assert state.ready
    assert await task_on(llm) == (THIS_COMPUTER, medium.alias)
