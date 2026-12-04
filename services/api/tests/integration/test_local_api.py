"""The local-mode routes (plan Task 8): `/v1/system`, `/v1/setup` and `/v1/llm/local-models`.

They exist only in local mode (spec: "`GET /v1/system` and `GET /v1/setup` exist only in local
mode. The Docker flavour answers 404"), while the OpenAPI schema always lists them, so the UI's
generated types know them. Errors answer in the app's problem format: `{"detail": "<message>"}`,
or the 422 list of `http.errors.validation_problem`.

The real services over the encrypted settings database, with fakes for the models folder, the
engine supervisor and the hardware probe (`local_fakes.py`).
"""

import asyncio
import json
import socket
from collections.abc import AsyncIterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any, cast
from unittest.mock import create_autospec

import httpx2
import huggingface_hub
import pytest
from hub_mirror import HubMirror, point_huggingface_hub_at
from local_fakes import (
    CHAT,
    KOKORO,
    POLL_S,
    POLLS,
    SMALL_Q8,
    SMALL_Q8_KEY,
    FakeFiles,
    FakeProbe,
    FakeSupervisor,
    eventually,
    local_llm,
    local_speech,
)
from pydantic import TypeAdapter

from vt_api import openapi
from vt_api.adapters.model_files import HfModelFiles
from vt_api.adapters.sql.database import Database
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.config import Settings
from vt_api.container import Container
from vt_api.domain.local_models import chat_single_file_repos
from vt_api.domain.speech import (
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_BASE_Q8,
    SpeechSettingsError,
    single_file_repos,
)
from vt_api.main import create_app
from vt_api.ports.speech import ModelFiles
from vt_api.services.engines import EngineSupervisor
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.local_models import LocalModelsService
from vt_api.services.notebook import NotebookService
from vt_api.services.setup import SetupService
from vt_api.services.speech import SpeechService
from vt_api.services.system import SystemService
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    LlmSettingsView,
    ProblemDetail,
    ValidationProblem,
)
from vt_contracts.local import (
    ChatRecommendation,
    GpuInfo,
    LocalChatModels,
    SetupState,
    SystemReport,
)

LUNAR_LAKE = GpuInfo(name="Intel(R) Graphics (LNL)", total_mb=23699, free_mb=13000, integrated=True)
BASE_URL = "http://127.0.0.1:41234"
"""Local mode answers only its loopback names (the Host check)."""
SMALL, MEDIUM, LARGE = CHAT["small"], CHAT["medium"], CHAT["large"]
_PROBLEM: TypeAdapter[ProblemDetail | ValidationProblem] = TypeAdapter(
    ProblemDetail | ValidationProblem
)


@dataclass
class World:
    files: FakeFiles
    supervisor: FakeSupervisor
    probe: FakeProbe
    llm: LlmService
    models_dir: Path
    container: Container


def _wire(
    files: ModelFiles,
    supervisor: FakeSupervisor,
    probe: FakeProbe,
    database: Database,
    models_dir: Path,
) -> Container:
    """Local mode's services as `container.py` wires them, over `files`."""
    engines = cast(EngineSupervisor, supervisor)
    llm = local_llm(SqlLlmConfigRepository(database))
    speech: SpeechService = local_speech(files, SqlSpeechSettingsRepository(database))
    system = SystemService(probe=probe, supervisor=engines, models_dir=models_dir)
    return Container(
        llm=llm,
        learner=create_autospec(LearnerService, instance=True),
        speech=speech,
        notebook=create_autospec(NotebookService, instance=True),
        library=create_autospec(LibraryService, instance=True),
        system=system,
        setup=SetupService(files=files, llm=llm, speech=speech, supervisor=engines, system=system),
        local_models=LocalModelsService(files=files, llm=llm, supervisor=engines),
    )


async def _close(container: Container) -> None:
    assert container.setup is not None
    assert container.local_models is not None
    await container.setup.aclose()
    await container.local_models.aclose()
    await container.speech.aclose()


@pytest.fixture
async def world(tmp_path: Path, database: Database) -> AsyncIterator[World]:
    log: list[str] = []
    files = FakeFiles(log)
    supervisor = FakeSupervisor(log)
    probe = FakeProbe([LUNAR_LAKE], ram_mb=(32768, 21000), disk_free_mb=120_000)
    models_dir = tmp_path / "models"
    models_dir.mkdir()
    container = _wire(files, supervisor, probe, database, models_dir)
    yield World(files, supervisor, probe, container.llm, models_dir, container)
    supervisor.release()
    files.release_all()
    await _close(container)
    await eventually(lambda: files.downloading is None and supervisor.settled)


def _local_settings(tmp_path: Path) -> Settings:
    settings = Settings(_env_file=None, local_engines_dir=tmp_path)
    assert settings.local
    return settings


def _client(app: Any) -> httpx2.AsyncClient:
    return httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app), base_url=BASE_URL)


@pytest.fixture
async def client(world: World, tmp_path: Path) -> AsyncIterator[httpx2.AsyncClient]:
    async with _client(create_app(_local_settings(tmp_path), world.container)) as http:
        yield http


def _detail(response: httpx2.Response) -> str:
    """The message of an error answered as `ProblemDetail` (`{"detail": "..."}`)."""
    detail = response.json()["detail"]
    assert isinstance(detail, str)
    assert detail
    return detail


async def _setup_state(client: httpx2.AsyncClient) -> SetupState:
    response = await client.get("/v1/setup")
    assert response.status_code == 200
    return SetupState.model_validate_json(response.content)


async def _settled(client: httpx2.AsyncClient, polls: int = POLLS) -> SetupState:
    for _ in range(polls):
        state = await _setup_state(client)
        if not state.running:
            return state
        await asyncio.sleep(POLL_S)
    pytest.fail("the queue never stopped")


async def _local_models(client: httpx2.AsyncClient) -> LocalChatModels:
    response = await client.get("/v1/llm/local-models")
    assert response.status_code == 200
    return LocalChatModels.model_validate_json(response.content)


# ---------------------------------------------------------------- where the routes exist

LOCAL_GETS = ["/v1/system", "/v1/setup", "/v1/llm/local-models"]


@pytest.mark.parametrize(
    ("mode", "local_routes", "mounted"),
    [
        pytest.param("docker", None, False, id="Docker: not there"),
        pytest.param("local", None, True, id="local mode: there"),
        pytest.param("docker", True, True, id="forced on, as the schema is written"),
        pytest.param("local", False, False, id="forced off"),
    ],
)
async def test_local_routes_exist_only_in_local_mode(
    world: World, tmp_path: Path, mode: str, local_routes: bool | None, mounted: bool
) -> None:
    settings = _local_settings(tmp_path) if mode == "local" else Settings(_env_file=None)
    app = create_app(settings, world.container, local_routes=local_routes)

    async with _client(app) as http:
        statuses = [(await http.get(path)).status_code for path in LOCAL_GETS]
        posted = await http.post("/v1/setup", json={"chat": "api"})
        others = await http.get("/v1/llm/settings")

    assert statuses == ([200] * 3 if mounted else [404] * 3)
    assert posted.status_code == (202 if mounted else 404)
    assert others.status_code == 200  # the rest of the api is there either way


def test_openapi_lists_the_local_routes() -> None:
    paths = json.loads(openapi.schema_json())["paths"]

    def schema(path: str, method: str, status: str) -> object:
        return paths[path][method]["responses"][status]["content"]["application/json"]["schema"]

    def ref(name: str) -> dict[str, str]:
        return {"$ref": f"#/components/schemas/{name}"}

    assert schema("/v1/system", "get", "200") == ref("SystemReport")
    assert schema("/v1/setup", "get", "200") == ref("SetupState")
    assert schema("/v1/setup", "post", "202") == ref("SetupState")
    assert schema("/v1/setup", "delete", "200") == ref("SetupState")
    body = paths["/v1/setup"]["post"]["requestBody"]["content"]["application/json"]["schema"]
    assert body == ref("SetupChoice")
    assert {"409", "422", "507"} <= set(paths["/v1/setup"]["post"]["responses"])

    assert schema("/v1/llm/local-models", "get", "200") == ref("LocalChatModels")
    download = "/v1/llm/local-models/{key}/download"
    assert schema(download, "post", "202") == ref("LocalChatModels")
    assert {"404", "409"} <= set(paths[download]["post"]["responses"])
    assert "204" in paths[download]["delete"]["responses"]
    model = "/v1/llm/local-models/{key}"
    assert {"204", "404", "409"} <= set(paths[model]["delete"]["responses"])


# ---------------------------------------------------------------- /v1/system


async def test_get_system(client: httpx2.AsyncClient, world: World) -> None:
    response = await client.get("/v1/system")

    assert response.status_code == 200
    report = SystemReport.model_validate_json(response.content)
    assert report.gpus == [LUNAR_LAKE]
    assert (report.ram_total_mb, report.ram_available_mb, report.disk_free_mb) == (
        32768,
        21000,
        120_000,
    )
    assert report.recommendation == ChatRecommendation(choice="local", tier="medium")
    assert report.engines == world.supervisor.status()
    assert world.probe.disk_paths == [world.models_dir]


# ---------------------------------------------------------------- /v1/setup


async def test_setup_round_trip(client: httpx2.AsyncClient, world: World) -> None:
    fresh = await _setup_state(client)
    assert (fresh.ready, fresh.running) == (False, False)
    assert [i.key for i in fresh.items] == [SMALL_Q8_KEY, "kokoro"]

    response = await client.post("/v1/setup", json={"chat": "local", "tier": "small"})

    assert response.status_code == 202
    started = SetupState.model_validate_json(response.content)
    assert started.running
    assert [i.key for i in started.items] == [SMALL_Q8_KEY, "kokoro", SMALL.key]
    done = await _settled(client)
    assert done.ready
    assert world.files.downloads == [SMALL_Q8, KOKORO, SMALL.model_id]
    settings = LlmSettingsView.model_validate_json((await client.get("/v1/llm/settings")).content)
    conversation = next(t for t in settings.tasks if t.task == "conversation")
    assert (conversation.provider_id, conversation.model) == (ENVIRONMENT_PROVIDER_ID, SMALL.alias)


async def test_setup_a_second_start_is_409(client: httpx2.AsyncClient, world: World) -> None:
    world.files.hold = True
    assert (await client.post("/v1/setup", json={"chat": "api"})).status_code == 202
    assert await world.files.at_gate() == SMALL_Q8

    response = await client.post("/v1/setup", json={"chat": "local", "tier": "small"})

    assert response.status_code == 409
    _detail(response)
    assert world.files.downloads == [SMALL_Q8]


async def test_setup_delete_cancels_the_queue(client: httpx2.AsyncClient, world: World) -> None:
    world.files.hold = True
    await client.post("/v1/setup", json={"chat": "local", "tier": "small"})
    assert await world.files.at_gate() == SMALL_Q8

    response = await client.delete("/v1/setup")

    assert response.status_code == 200
    assert not SetupState.model_validate_json(response.content).running
    assert world.files.cancels == 1
    assert world.files.downloading is None
    assert world.files.downloads == [SMALL_Q8]


@pytest.mark.parametrize(
    "body",
    [
        pytest.param({"chat": "local"}, id="local without a tier"),
        pytest.param({"chat": "local", "tier": "huge"}, id="an unknown tier"),
        pytest.param({"chat": "cloud"}, id="an unknown choice"),
        pytest.param({}, id="no choice"),
    ],
)
async def test_setup_a_malformed_choice_is_422(
    client: httpx2.AsyncClient, world: World, body: dict[str, str]
) -> None:
    response = await client.post("/v1/setup", json=body)

    assert response.status_code == 422
    _PROBLEM.validate_python(response.json())
    assert world.files.downloads == []
    assert not (await _setup_state(client)).running


async def test_setup_what_does_not_fit_is_507(client: httpx2.AsyncClient, world: World) -> None:
    world.probe.free_mb = 400

    response = await client.post("/v1/setup", json={"chat": "local", "tier": "medium"})

    assert response.status_code == 507
    assert "disk" in _detail(response).lower()
    assert world.files.downloads == []


# ---------------------------------------------------------------- /v1/llm/local-models


async def test_local_models_round_trip(client: httpx2.AsyncClient, world: World) -> None:
    listed = await _local_models(client)
    assert [m.key for m in listed.models] == [SMALL.key, MEDIUM.key, LARGE.key]
    assert {m.state for m in listed.models} == {"available"}

    response = await client.post(f"/v1/llm/local-models/{LARGE.key}/download")

    assert response.status_code == 202
    LocalChatModels.model_validate_json(response.content)
    await eventually(
        lambda: LARGE.model_id in world.files.models and world.supervisor.completed > 0
    )
    installed = await _local_models(client)
    assert next(m for m in installed.models if m.key == LARGE.key).state == "installed"

    response = await client.delete(f"/v1/llm/local-models/{LARGE.key}")

    assert response.status_code == 204
    assert world.files.deleted == [LARGE.model_id]


async def test_local_models_delete_download_cancels_it(
    client: httpx2.AsyncClient, world: World
) -> None:
    world.files.hold = True
    await client.post(f"/v1/llm/local-models/{SMALL.key}/download")
    assert await world.files.at_gate() == SMALL.model_id

    response = await client.delete(f"/v1/llm/local-models/{SMALL.key}/download")

    assert response.status_code == 204
    assert world.files.cancels == 1
    assert world.files.downloading is None


@pytest.mark.parametrize(
    ("method", "path"),
    [
        pytest.param("POST", "/v1/llm/local-models/chat-huge/download", id="download"),
        pytest.param("DELETE", "/v1/llm/local-models/chat-huge", id="uninstall"),
    ],
)
async def test_local_models_unknown_is_404(
    client: httpx2.AsyncClient, world: World, method: str, path: str
) -> None:
    response = await client.request(method, path)

    assert response.status_code == 404
    _detail(response)
    assert (world.files.downloads, world.files.deleted) == ([], [])


async def test_local_models_uninstall_in_use_is_409(
    client: httpx2.AsyncClient, world: World
) -> None:
    """The conversation runs on the medium tier ("This computer"'s model until another is
    picked)."""
    world.files.models.add(MEDIUM.model_id)

    response = await client.delete(f"/v1/llm/local-models/{MEDIUM.key}")

    assert response.status_code == 409
    assert "in use" in _detail(response).lower()
    assert world.files.deleted == []


async def test_local_models_download_while_the_setup_downloads_is_409(
    client: httpx2.AsyncClient, world: World
) -> None:
    world.files.hold = True
    await client.post("/v1/setup", json={"chat": "api"})
    assert await world.files.at_gate() == SMALL_Q8

    response = await client.post(f"/v1/llm/local-models/{SMALL.key}/download")

    assert response.status_code == 409
    _detail(response)
    assert world.files.downloads == [SMALL_Q8]


# ---------------------------------------------------------------- audit: never stranded


async def test_setup_two_posts_at_once_one_202_one_409(
    client: httpx2.AsyncClient, world: World
) -> None:
    world.files.hold = True

    first, second = await asyncio.gather(
        client.post("/v1/setup", json={"chat": "local", "tier": "small"}),
        client.post("/v1/setup", json={"chat": "api"}),
    )

    assert sorted([first.status_code, second.status_code]) == [202, 409]
    _detail(first if first.status_code == 409 else second)
    world.files.release_all()
    assert not (await _settled(client)).running
    assert len(world.files.downloads) == len(set(world.files.downloads))


async def test_setup_a_disk_that_fills_up_midway_shows_on_the_item_and_try_again_resumes(
    client: httpx2.AsyncClient, world: World
) -> None:
    """Review Focus 4 through the routes: the up-front check passed, then the disk filled up
    during Kokoro. The item says so; its partial file stays; "Try again" continues it."""
    message = (
        f"Not enough disk space to finish {KOKORO}: free some space, then try again to continue it."
    )
    world.files.fail[KOKORO] = SpeechSettingsError(507, message)

    assert (await client.post("/v1/setup", json={"chat": "api"})).status_code == 202
    failed = await _settled(client)

    kokoro = next(i for i in failed.items if i.key == "kokoro")
    assert (kokoro.state, kokoro.error) == ("failed", message)
    assert not failed.ready
    assert KOKORO in world.files.partial
    assert world.files.cancels == 0

    assert (await client.post("/v1/setup", json={"chat": "api"})).status_code == 202
    resumed = await _settled(client)

    assert resumed.voice_ready
    assert all(i.error is None for i in resumed.items)
    assert world.files.downloads == [SMALL_Q8, KOKORO, KOKORO]


@pytest.mark.parametrize(
    ("method", "path", "body"),
    [
        pytest.param("POST", f"/v1/llm/local-models/{SMALL.key}/download", None, id="local model"),
        pytest.param(
            "POST",
            f"/v1/speech/models/{LOCAL_BASE_Q8.key}/download",
            {"activate": False},
            id="Settings → Voice",
        ),
    ],
)
async def test_no_other_download_starts_while_the_first_run_queue_runs(
    client: httpx2.AsyncClient, world: World, method: str, path: str, body: dict[str, bool] | None
) -> None:
    """Between two of the queue's downloads (the engines restart for the first) no download is
    running, but the queue is: another download now would run beside the queue's next one in
    the one models folder (Task 8 ruling: one download at a time, through one `HfModelFiles`)."""
    world.supervisor.hold = True
    assert (await client.post("/v1/setup", json={"chat": "api"})).status_code == 202
    await eventually(lambda: world.supervisor.entered == 1)
    assert world.files.downloading is None
    assert (await _setup_state(client)).running

    response = await client.request(method, path, json=body)

    assert response.status_code == 409
    _detail(response)
    world.supervisor.release()
    done = await _settled(client)
    assert done.voice_ready
    assert world.files.downloads == [SMALL_Q8, KOKORO]


# ---------------------------------------------------------------- audit: offline, then online

SMALL_Q8_FILE = SMALL_Q8.rsplit("/", 1)[-1]
MIRROR = {
    "ggerganov/whisper.cpp": {SMALL_Q8_FILE: b"whisper small.en q8 " * 512},
    KOKORO: {KOKORO_MODEL_FILE: b"kokoro model " * 512, KOKORO_MMPROJ_FILE: b"mmproj " * 1024},
    SMALL.model_id.rsplit("/", 1)[0]: {SMALL.model_id.rsplit("/", 1)[1]: b"gemma 1b " * 1024},
}
REAL_DOWNLOAD_POLLS = 60_000
"""About a minute: each real download starts a Python worker."""


def _closed_port() -> int:
    """A loopback port nothing listens on: the Hub, unreachable."""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
    return port


async def test_setup_offline_ends_on_a_message_and_try_again_online_finishes(
    tmp_path: Path, database: Database, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Anti-goal: "The first run strands the learner" — no network ends on a clear message, never
    a spinner; once online, "Try again" finishes. The real models folder and download worker,
    against a Hub that refuses connections, then a local mirror of it."""
    models_dir = tmp_path / "José Pérez" / "models"
    files = HfModelFiles(
        models_dir,
        single_file_repos=single_file_repos(SMALL_Q8) | chat_single_file_repos(),
        poll_s=0.05,
        resume=True,
    )
    supervisor = FakeSupervisor()
    container = _wire(files, supervisor, FakeProbe([LUNAR_LAKE]), database, models_dir)
    point_huggingface_hub_at(f"http://127.0.0.1:{_closed_port()}", monkeypatch)
    try:
        async with _client(create_app(_local_settings(tmp_path), container)) as client:
            assert (await client.get("/v1/system")).status_code == 200  # no network needed

            started = await client.post("/v1/setup", json={"chat": "local", "tier": "small"})
            assert started.status_code == 202
            async with asyncio.timeout(60):
                offline = await _settled(client, REAL_DOWNLOAD_POLLS)

            first = offline.items[0]
            assert first.key == SMALL_Q8_KEY
            assert first.state == "failed"
            assert first.error is not None
            assert "Hugging Face" in first.error
            assert all(i.state == "needed" for i in offline.items[1:])
            assert not offline.ready

            with HubMirror(MIRROR) as mirror:
                point_huggingface_hub_at(mirror.url, monkeypatch)
                again = await client.post("/v1/setup", json={"chat": "local", "tier": "small"})
                assert again.status_code == 202
                async with asyncio.timeout(120):
                    online = await _settled(client, REAL_DOWNLOAD_POLLS)

            assert [(i.key, i.state) for i in online.items] == [
                (SMALL_Q8_KEY, "done"),
                ("kokoro", "done"),
                (SMALL.key, "done"),
            ]
            assert online.ready
            assert supervisor.completed == 3
            settings = LlmSettingsView.model_validate_json(
                (await client.get("/v1/llm/settings")).content
            )
            conversation = next(t for t in settings.tasks if t.task == "conversation")
            assert (conversation.provider_id, conversation.model) == (
                ENVIRONMENT_PROVIDER_ID,
                SMALL.alias,
            )
    finally:
        await _close(container)
        huggingface_hub.close_session()
