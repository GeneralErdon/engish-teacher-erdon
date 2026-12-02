"""Containers for the integration tests: `just test-containers` and `just test-ollama`.

- `wiremock`: a recording HTTP mock that stands in for the chat providers. Stub a response with
  `.stub()`, then read what the api sent with `.requests()`. One container serves the session;
  every test that uses it starts from a clean mock: no stubs, an empty journal.
- `ollama`: a real Ollama serving the smallest chat model it has.
- `start_api`: the real api (production wiring) on a new encrypted database, to point at them.

Mark each test with the marker of the fixture it uses, or it runs in `just test-py`, which has
no Docker: `@pytest.mark.containers` for `wiremock`, `@pytest.mark.ollama` for `ollama`.
Collection stops with an error when a marker is missing.

Without a reachable Docker engine (or a compatible one, such as Podman through `DOCKER_HOST`),
the tests skip with "Docker is not reachable". Under CI (`CI` set) they fail instead: a job
whose every test skipped would pass.
"""

import gc
import os
import warnings
from collections.abc import Callable, Iterator, Mapping
from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx2
import pytest
from fastapi.testclient import TestClient
from testcontainers.core.container import DockerContainer
from testcontainers.core.docker_client import DockerClient
from testcontainers.core.wait_strategies import HttpWaitStrategy

from vt_api.adapters.secret_key import generate
from vt_api.config import Settings
from vt_api.main import create_app

WIREMOCK_IMAGE = "wiremock/wiremock:3.13.2-alpine"
WIREMOCK_PORT = 8080
OLLAMA_IMAGE = "ollama/ollama:0.40.19"
OLLAMA_PORT = 11434
OLLAMA_MODEL = "smollm2:135m-instruct-q4_0"
"""SmolLM2 135M Instruct, 4-bit: about 92 MB, among the smallest chat models Ollama serves."""
OLLAMA_PULL_TIMEOUT_S = 600.0

_FIXTURE_MARKERS = {"wiremock": "containers", "ollama": "ollama"}


@pytest.hookimpl(tryfirst=True)
def pytest_collection_modifyitems(items: list[pytest.Item]) -> None:
    """Runs before `-m` deselects: a container test without its marker is an error, not a test
    that `just test-py` runs without Docker."""
    for item in items:
        if not isinstance(item, pytest.Function):
            continue
        for fixture, marker in _FIXTURE_MARKERS.items():
            if fixture in item.fixturenames and item.get_closest_marker(marker) is None:
                raise pytest.UsageError(
                    f"{item.nodeid} uses the `{fixture}` fixture: mark it @pytest.mark.{marker}"
                )


def _skip_without_docker() -> None:
    with warnings.catch_warnings():
        # When the engine does not answer, docker-py raises and leaves its socket open; with
        # `filterwarnings = error`, the ResourceWarning would fail the session. Collect the socket
        # here, where that warning is ignored.
        warnings.simplefilter("ignore", ResourceWarning)
        try:
            DockerClient().client.close()
            reachable = True
        except Exception:  # docker-py's DockerException, whatever the cause
            reachable = False
        gc.collect()
    if not reachable:
        if os.environ.get("CI"):
            # A CI job that skipped every test would still go green.
            pytest.fail("Docker is not reachable, and CI runs these tests: they need it there")
        pytest.skip("Docker is not reachable")


def _base_url(container: DockerContainer, port: int) -> str:
    return f"http://{container.get_container_host_ip()}:{container.get_exposed_port(port)}"


@dataclass(frozen=True, slots=True)
class WireMock:
    """A running WireMock (https://wiremock.org/docs/standalone/admin-api-reference/)."""

    base_url: str

    def stub(self, mapping: dict[str, Any]) -> None:
        """Add a stub mapping: `{"request": {...}, "response": {...}}`."""
        httpx2.post(f"{self.base_url}/__admin/mappings", json=mapping).raise_for_status()

    def requests(self) -> list[dict[str, Any]]:
        """The request journal, oldest first: each entry's `request` has `url`, `method`,
        `headers` and `body`."""
        response = httpx2.get(f"{self.base_url}/__admin/requests")
        response.raise_for_status()
        journal: list[dict[str, Any]] = response.json()["requests"]
        return journal[::-1]  # WireMock lists the newest first

    def reset(self) -> None:
        """Remove every stub and empty the journal."""
        httpx2.post(f"{self.base_url}/__admin/reset").raise_for_status()


@dataclass(frozen=True, slots=True)
class Ollama:
    """A running Ollama: `base_url` is its root (`/api/...`; the OpenAI API is under `/v1`)."""

    base_url: str
    model: str


@pytest.fixture(scope="session")
def wiremock() -> Iterator[WireMock]:
    """One WireMock for the session. `_fresh_wiremock` resets it before each test."""
    _skip_without_docker()
    container = (
        DockerContainer(WIREMOCK_IMAGE)
        .with_exposed_ports(WIREMOCK_PORT)
        .waiting_for(HttpWaitStrategy(WIREMOCK_PORT, "/__admin/health").for_status_code(200))
    )
    with container:
        yield WireMock(base_url=_base_url(container, WIREMOCK_PORT))


@pytest.fixture(autouse=True)
def _fresh_wiremock(request: pytest.FixtureRequest) -> None:
    """Each test that uses `wiremock`, directly or through another fixture, starts with no stubs
    and an empty journal. Runs after the session and module fixtures: stub in the test, or in a
    function-scoped fixture."""
    if "wiremock" in request.fixturenames:
        mock: WireMock = request.getfixturevalue("wiremock")
        mock.reset()


@pytest.fixture(scope="session")
def ollama() -> Iterator[Ollama]:
    _skip_without_docker()
    container = (
        DockerContainer(OLLAMA_IMAGE)
        .with_exposed_ports(OLLAMA_PORT)
        .waiting_for(HttpWaitStrategy(OLLAMA_PORT, "/api/version").for_status_code(200))
    )
    with container:
        base_url = _base_url(container, OLLAMA_PORT)
        pulled = httpx2.post(
            f"{base_url}/api/pull",
            json={"model": OLLAMA_MODEL, "stream": False},
            timeout=OLLAMA_PULL_TIMEOUT_S,
        )
        if pulled.status_code != httpx2.codes.OK:
            pytest.fail(f"Ollama could not pull {OLLAMA_MODEL}: {pulled.text}")
        yield Ollama(base_url=base_url, model=OLLAMA_MODEL)


type StartApi = Callable[[Mapping[str, str]], TestClient]
"""Starts the real api with these `VT_*` variables (see `start_api`)."""


@pytest.fixture
def start_api(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[StartApi]:
    """The api as `uvicorn --factory vt_api.main:create_app` runs it: the production wiring
    (`build_container`, the real SDK adapters) and `Settings` read from `VT_*` alone, never a
    `.env` file. Its database is a new SQLCipher file in `tmp_path`, with a generated master key
    and no keyring.

    Call it with more `VT_*` variables, such as `VT_LLM_BASE_URL`; the app stops after the test.
    """
    defaults = {
        "VT_DATABASE_URL": f"sqlite:///{tmp_path}/voice-tutor.db",
        "VT_SECRET_KEY": generate(),
        "VT_SECRET_KEY_FILE": str(tmp_path / "secret.key"),
        "VT_KEYRING": "false",
        "VT_NOTES_DIR": str(tmp_path / "notes"),  # never the real /data/notes
    }
    with ExitStack() as running:

        def start(variables: Mapping[str, str]) -> TestClient:
            for name, value in {**defaults, **variables}.items():
                monkeypatch.setenv(name, value)
            client = TestClient(create_app(Settings(_env_file=None)))
            return running.enter_context(client)  # runs the lifespan: opens the database

        yield start
