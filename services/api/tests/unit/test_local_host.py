"""The Host check (spec: "The api: local mode", Security; anti-goal: DNS rebinding). In local mode
the api answers only requests addressed to its loopback names, whatever the port: a page whose
name was rebound to 127.0.0.1 still sends its own name. Docker mode is reached by any name, as
today (a home server on the LAN)."""

from collections.abc import Iterator
from pathlib import Path
from unittest.mock import NonCallableMagicMock, create_autospec

import pytest
from fastapi.middleware.cors import CORSMiddleware
from fastapi.middleware.trustedhost import TrustedHostMiddleware
from fastapi.testclient import TestClient
from starlette.middleware import Middleware
from starlette.testclient import WebSocketDenialResponse
from starlette.types import Message, Scope
from starlette.websockets import WebSocketDisconnect

from vt_api.config import Settings
from vt_api.container import Container
from vt_api.main import create_app


def _client(settings: Settings) -> Iterator[TestClient]:
    app = create_app(settings, container=create_autospec(Container, instance=True))
    with TestClient(app) as client:
        yield client


@pytest.fixture
def local(tmp_path: Path) -> Iterator[TestClient]:
    settings = Settings(_env_file=None, local_engines_dir=tmp_path)
    assert settings.local
    yield from _client(settings)


@pytest.fixture
def docker() -> Iterator[TestClient]:
    settings = Settings(_env_file=None)
    yield from _client(settings)


OWN_NAMES = [
    "127.0.0.1:1234",
    "localhost:1234",
    "127.0.0.1",
    "localhost",
    "LOCALHOST:1234",  # names are not case-sensitive
]
OTHER_NAMES = [
    "evil.example",
    "evil.example:1234",
    "localhost.evil.example:1234",
    "127.0.0.1.nip.io:1234",
    "192.168.1.10:1234",
    "voice-tutor.lan",
    # Loopback too, but not what the app uses: it always asks for 127.0.0.1.
    "[::1]:1234",
    "[::1]",
    "127.0.0.2:1234",
    "0.0.0.0:1234",
    "localhost.:1234",
    # Malformed or empty.
    "",
    "localhost:abc",
    "127.0.0.1:1234:1234",
]


@pytest.mark.parametrize("host", OWN_NAMES)
def test_local_mode_answers_its_loopback_names(local: TestClient, host: str) -> None:
    assert local.get("/healthz", headers={"Host": host}).status_code == 200
    # The conversation socket too (no Origin: not a browser, as the origin check allows).
    with local.websocket_connect("/ws/session", headers={"Host": host}):
        pass


@pytest.mark.parametrize("host", OTHER_NAMES)
def test_local_mode_refuses_other_hosts(local: TestClient, host: str) -> None:
    assert local.get("/healthz", headers={"Host": host}).status_code == 400
    assert local.get("/v1/llm/settings", headers={"Host": host}).status_code == 400

    # A rebound page's socket: its Origin matches its Host, so the origin check alone lets it in.
    with (
        pytest.raises(WebSocketDenialResponse) as refused,
        local.websocket_connect("/ws/session", headers={"Host": host, "Origin": f"http://{host}"}),
    ):
        pass

    assert refused.value.status_code == 400


def test_local_mode_checks_the_host_before_cors(local: TestClient) -> None:
    """The check comes before anything else: CORS answers a preflight by itself, so a check
    behind it would let the preflight through."""
    preflight = local.options(
        "/v1/llm/settings",  # DELETE forgets every saved provider
        headers={
            "Host": "evil.example",
            "Origin": "tauri://localhost",
            "Access-Control-Request-Method": "DELETE",
        },
    )

    assert preflight.status_code == 400
    assert "access-control-allow-origin" not in preflight.headers


@pytest.mark.parametrize("host", ["voice-tutor.lan", "192.168.1.10:8080", "localhost:8080"])
def test_docker_mode_accepts_any_host(docker: TestClient, host: str) -> None:
    assert docker.get("/healthz", headers={"Host": host}).status_code == 200
    with docker.websocket_connect("/ws/session", headers={"Host": host}):
        pass


def test_local_mode_keeps_cors_and_the_origin_check(local: TestClient) -> None:
    """The Host check is added, not swapped in: CORS and the WebSocket origin check stay."""
    own = {"Host": "127.0.0.1:1234"}

    app = local.get("/healthz", headers={**own, "Origin": "tauri://localhost"})
    page = local.get("/healthz", headers={**own, "Origin": "https://evil.example"})
    with (
        pytest.raises(WebSocketDisconnect) as closed,
        local.websocket_connect("/ws/session", headers={**own, "Origin": "https://evil.example"}),
    ):
        pass

    assert app.headers["access-control-allow-origin"] == "tauri://localhost"
    assert "access-control-allow-origin" not in page.headers
    assert not isinstance(closed.value, WebSocketDenialResponse)  # the route itself closed it
    assert closed.value.code == 1008


@pytest.mark.parametrize(
    ("method", "path"),
    [
        ("GET", "/"),  # the UI, when the api serves it
        ("GET", "/openapi.json"),
        ("GET", "/docs"),
        ("GET", "/nowhere"),
        ("POST", "/v1/llm/providers"),
        ("PUT", "/v1/learner"),
        ("DELETE", "/v1/llm/settings"),
    ],
)
def test_local_mode_refuses_other_hosts_everywhere(tmp_path: Path, method: str, path: str) -> None:
    """Every route, the static UI and the docs included; and a refused request reaches no
    service, so it changes nothing."""
    ui = tmp_path / "ui"
    ui.mkdir()
    (ui / "index.html").write_text("<h1>voice-tutor</h1>", encoding="utf-8")
    container: NonCallableMagicMock = create_autospec(Container, instance=True)
    settings = Settings(_env_file=None, local_engines_dir=tmp_path, ui_dir=ui)

    with TestClient(create_app(settings, container), raise_server_exceptions=False) as client:
        refused = client.request(method, path, headers={"Host": "evil.example"}, json={})
        assert refused.status_code == 400
        assert container.mock_calls == []

        # The same request with the api's own name does reach the services (the fake answers
        # nonsense, hence no status check): the check above observes something.
        client.delete("/v1/llm/settings", headers={"Host": "127.0.0.1:1234"})
        assert container.mock_calls != []


async def test_local_mode_refuses_a_request_without_host(tmp_path: Path) -> None:
    """HTTP/1.0 allows a request with no Host at all (the test client always sends one)."""
    settings = Settings(_env_file=None, local_engines_dir=tmp_path)
    app = create_app(settings, container=create_autospec(Container, instance=True))
    scope: Scope = {
        "type": "http",
        "asgi": {"version": "3.0"},
        "http_version": "1.0",
        "method": "GET",
        "scheme": "http",
        "path": "/healthz",
        "raw_path": b"/healthz",
        "root_path": "",
        "query_string": b"",
        "headers": [],
        "client": ("127.0.0.1", 50000),
        "server": ("127.0.0.1", 1234),
    }
    sent: list[Message] = []

    async def receive() -> Message:
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message: Message) -> None:
        sent.append(message)

    await app(scope, receive, send)

    assert sent[0]["type"] == "http.response.start"
    assert sent[0]["status"] == 400


def _classes(stack: list[Middleware]) -> list[object]:
    """The middleware classes, outermost first."""
    return [middleware.cls for middleware in stack]


def test_docker_mode_adds_no_middleware() -> None:
    """Docker's middleware stays as it was (CORS alone): no Host check, however configured."""
    app = create_app(Settings(_env_file=None), container=create_autospec(Container, instance=True))

    assert _classes(app.user_middleware) == [CORSMiddleware]


def test_local_mode_checks_the_host_first(tmp_path: Path) -> None:
    """Outermost (Starlette's first), with the two loopback names and no wildcard."""
    settings = Settings(_env_file=None, local_engines_dir=tmp_path)
    app = create_app(settings, container=create_autospec(Container, instance=True))

    stack = app.user_middleware
    assert _classes(stack) == [TrustedHostMiddleware, CORSMiddleware]
    allowed = stack[0].kwargs["allowed_hosts"]
    assert isinstance(allowed, list)
    assert sorted(allowed) == ["127.0.0.1", "localhost"]
