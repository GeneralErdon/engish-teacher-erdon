"""Each AI task on its own provider and model, and each key on its own server, through the real
api against a recording mock.

The api is the production app (`start_api`: `create_app`, `build_container`, the real SDK
adapters, a SQLCipher file in `tmp_path`). WireMock imitates the providers, each under its own
path prefix and answering only its own key, built at run time:

- `/openai/v1`: the Chat Completions API (`chat/completions` streamed as SSE, `models`);
- `/anthropic`: the Messages API (`/v1/messages` streamed as SSE, `/v1/models`);
- `/ollama`: Ollama Cloud (`/api/tags`, and chat over `/v1/chat/completions`);
- `/environment/v1`: the environment's provider (`VT_LLM_*`), on the Chat Completions API;
- `/custom/v1`: a custom OpenAI-compatible server.

Under a prefix, a request without its key gets a 401. The stubs are built here, not in mapping
files, because the keys exist only at run time.

No assertion prints a key: a test report is one of the places a key must never reach.
"""

import json
import logging
import socket
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

import anyio
import httpx2
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel
from starlette.testclient import WebSocketTestSession
from starlette.types import Message

from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    ConnectionTestResult,
    LlmSettingsView,
    LlmTask,
    ModelList,
    ProviderKind,
    WireProtocol,
)
from vt_contracts.ws import (
    SERVER_EVENT,
    AssistantTextDone,
    Correction,
    ErrorEvent,
    InputText,
    ServerEvent,
    SessionEnd,
    SessionReady,
    SessionStart,
)

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from containers.conftest import StartApi, WireMock

# Built, not literals: secret scanners flag key-like literals.
ENVIRONMENT_KEY = "fake" * 3 + "1001"
OPENAI_KEY = "fake" * 3 + "2002"
ANTHROPIC_KEY = "fake" * 3 + "3003"
OLLAMA_KEY = "fake" * 3 + "4004"
CUSTOM_KEY = "fake" * 3 + "5005"
WRONG_KEY = "nope" * 3 + "4010"  # nobody's: every mocked provider answers it with a 401

NO_KEY = "none"
"""What the SDKs send when a provider has no key (`chat_factory.NO_KEY`)."""

ENVIRONMENT_MODEL = "m-env"
REPLY = "Nice! What did you do there?"
LEARNER_SAID = "I have went to the beach"
CORRECTION = {
    "corrected": "I went to the beach",
    "items": [
        {
            "original": "have went",
            "suggestion": "went",
            "kind": "grammar",
            "explanation": "Pasado simple.",
        }
    ],
}
CORRECTIONS_PROMPT = "corrections as JSON"
"""In the corrections task's system prompt (`teacher/prompts.py`), never in the reply's."""
NOTES_PROMPT = "You take notes for an English learner"
"""In the Notes pass's system prompt (`teacher/prompts.py`), and so in its retry. The
note-taker sends it after every conversation here; its other prompts (checks, material) never
come, since the mock's reply is no JSON and the Notes pass gives up."""

TURN_TIMEOUT_S = 15.0
QUIET_S = 1.0
"""How long the socket stays silent before a test takes it that nothing more is coming."""

REASON_MESSAGES = {
    "auth": "The provider rejected the API key (HTTP 401).",
    "not_found": "Not found (HTTP 404): check the base URL and the model name.",
    "rate_limited": "Rate limit or quota reached (HTTP 429). Try again later.",
}
"""What `POST /v1/llm/test` says for each `ProviderError` reason (`provider_errors.py`)."""

CORRECTIONS_FAILED = (
    "Corrections are unavailable: The provider rejected the API key (HTTP 401). Check the "
    "Corrections task in Settings → Language model."
)

_ANTHROPIC_ERROR_TYPES = {
    400: "invalid_request_error",
    401: "authentication_error",
    404: "not_found_error",
    429: "rate_limit_error",
}

# ---------------------------------------------------------------- the mocked providers


@dataclass(frozen=True, slots=True)
class Mocked:
    """A provider WireMock imitates: its preset, where it lives, and the one key it accepts."""

    owner: str
    """Whose key it is; also the first segment of every path under it (`/<owner>/...`)."""
    name: str
    """Its name in the api's registry."""
    kind: ProviderKind
    protocol: WireProtocol
    root: str
    """The path of the base URL the user enters."""
    key: str = field(repr=False)
    """Out of the repr: pytest prints the arguments of a failing test."""

    def base_url(self, wiremock: WireMock) -> str:
        return f"{wiremock.base_url}{self.root}"

    @property
    def chat_path(self) -> str:
        match self.protocol:
            case "anthropic":
                return f"{self.root}/v1/messages"
            case "ollama":
                return f"{self.root}/v1/chat/completions"
            case "openai":
                return f"{self.root}/chat/completions"

    @property
    def models_path(self) -> str:
        match self.protocol:
            case "anthropic":
                return f"{self.root}/v1/models"
            case "ollama":
                return f"{self.root}/api/tags"
            case "openai":
                return f"{self.root}/models"

    def _with_key(self) -> dict[str, Any]:
        if self.protocol == "anthropic":
            return {"X-Api-Key": {"equalTo": self.key}}
        return {"Authorization": {"equalTo": f"Bearer {self.key}"}}

    def serves(self, wiremock: WireMock, model: str, text: str) -> None:
        """Chat requests for `model`, with the key, get `text` streamed back."""
        request = {
            "method": "POST",
            "urlPath": self.chat_path,
            "headers": self._with_key(),
            "bodyPatterns": [{"matchesJsonPath": {"expression": "$.model", "equalTo": model}}],
        }
        stream = (
            _anthropic_stream(model, text) if self.protocol == "anthropic" else _sse(model, text)
        )
        response = {"status": 200, "headers": {"Content-Type": "text/event-stream"}, "body": stream}
        wiremock.stub({"priority": 5, "request": request, "response": response})

    def lists(self, wiremock: WireMock, models: Sequence[str]) -> None:
        """Model lists asked with the key get `models`, in the protocol's shape."""
        request = {"method": "GET", "urlPath": self.models_path, "headers": self._with_key()}
        response = {"status": 200, "jsonBody": _model_list(self.protocol, models)}
        wiremock.stub({"priority": 5, "request": request, "response": response})

    def refuses_other_keys(self, wiremock: WireMock) -> None:
        """Whatever no other stub answers under the prefix (a missing or wrong key) gets a 401."""
        request = {"urlPathPattern": f"/{self.owner}/.*"}
        wiremock.stub({"priority": 9, "request": request, "response": self._error(401, "bad key")})

    def fails(self, wiremock: WireMock, status: int, message: str, *, model: str = "") -> None:
        """Answer `status`, with `message` in the protocol's error body: chat requests for
        `model` that carry the key, or, without a model, every request under the prefix."""
        request: dict[str, Any] = {"urlPathPattern": f"/{self.owner}/.*"}
        if model:
            request = {
                "method": "POST",
                "urlPath": self.chat_path,
                "headers": self._with_key(),
                "bodyPatterns": [{"matchesJsonPath": {"expression": "$.model", "equalTo": model}}],
            }
        wiremock.stub({"priority": 1, "request": request, "response": self._error(status, message)})

    def _error(self, status: int, message: str) -> dict[str, Any]:
        if self.protocol == "anthropic":
            error_type = _ANTHROPIC_ERROR_TYPES.get(status, "api_error")
            body: dict[str, Any] = {
                "type": "error",
                "error": {"type": error_type, "message": message},
            }
        else:
            body = {"error": {"message": message, "type": "invalid_request_error", "code": None}}
        # No retry: the SDKs would retry a 429 or 5xx once, after a backoff that only slows the
        # tests; what is under test is the error that reaches the user.
        return {"status": status, "headers": {"x-should-retry": "false"}, "jsonBody": body}


ENVIRONMENT = Mocked(
    "environment",
    "OpenAI-compatible (environment)",
    "openai_compatible",
    "openai",
    "/environment/v1",
    ENVIRONMENT_KEY,
)
OPENAI = Mocked("openai", "OpenAI (mock)", "openai", "openai", "/openai/v1", OPENAI_KEY)
ANTHROPIC = Mocked(
    "anthropic", "Anthropic (mock)", "anthropic", "anthropic", "/anthropic", ANTHROPIC_KEY
)
OLLAMA = Mocked("ollama", "Ollama Cloud (mock)", "ollama_cloud", "ollama", "/ollama", OLLAMA_KEY)
CUSTOM = Mocked("custom", "Custom (mock)", "openai_compatible", "openai", "/custom/v1", CUSTOM_KEY)
REGISTERED = (OPENAI, ANTHROPIC, OLLAMA)
"""One registered provider per protocol."""


def _sse(model: str, text: str) -> str:
    """A Chat Completions stream: `text` in two chunks."""
    half = len(text) // 2
    chunks = [
        {
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": model,
            "choices": [{"index": 0, "delta": {"content": part}, "finish_reason": None}],
        }
        for part in (text[:half], text[half:])
    ]
    return "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"


def _anthropic_stream(model: str, text: str) -> str:
    """A Messages API stream with one text block."""
    message: dict[str, Any] = {
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": model,
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    }
    events: list[tuple[str, dict[str, Any]]] = [
        ("message_start", {"type": "message_start", "message": message}),
        (
            "content_block_start",
            {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""},
            },
        ),
        (
            "content_block_delta",
            {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text},
            },
        ),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        (
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                "usage": {"output_tokens": 8},
            },
        ),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {name}\ndata: {json.dumps(data)}\n\n" for name, data in events)


def _model_list(protocol: WireProtocol, models: Sequence[str]) -> dict[str, Any]:
    match protocol:
        case "anthropic":
            return {
                "data": [
                    {
                        "id": model,
                        "type": "model",
                        "display_name": model,
                        "created_at": "2026-01-01T00:00:00Z",
                    }
                    for model in models
                ],
                "has_more": False,
                "first_id": models[0],
                "last_id": models[-1],
            }
        case "ollama":
            return {"models": [{"name": model} for model in models]}
        case "openai":
            return {
                "object": "list",
                "data": [
                    {"id": model, "object": "model", "created": 0, "owned_by": "mock"}
                    for model in models
                ],
            }


def _refused_url() -> str:
    """A local port with nothing listening on it."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
    return f"http://127.0.0.1:{port}"


# ---------------------------------------------------------------- what the mock received


@dataclass(frozen=True, slots=True)
class Seen:
    """One request WireMock received, and its answer."""

    method: str
    url: str
    """With the query, if any."""
    headers: Mapping[str, str]
    """Names in lower case."""
    body: str
    status: int

    @property
    def path(self) -> str:
        return self.url.split("?", 1)[0]

    @property
    def prefix(self) -> str:
        """The first path segment: whose server the request reached."""
        return self.path.split("/")[1]

    @property
    def model(self) -> str | None:
        if not self.body:
            return None
        model: str | None = json.loads(self.body).get("model")
        return model

    @property
    def task(self) -> LlmTask:
        """Which task's prompt the request carried."""
        if NOTES_PROMPT in self.body:
            return "notes"
        return "corrections" if CORRECTIONS_PROMPT in self.body else "conversation"

    @property
    def credentials(self) -> list[str]:
        """What its key headers carry (`x-api-key`, `authorization` without `Bearer `)."""
        values = [self.headers.get("x-api-key"), self.headers.get("authorization")]
        return [value.removeprefix("Bearer ") for value in values if value is not None]


def _journal(wiremock: WireMock) -> list[Seen]:
    seen = []
    for entry in wiremock.requests():
        request = entry["request"]
        headers = {
            name.lower(): value if isinstance(value, str) else ", ".join(value)
            for name, value in request["headers"].items()
        }
        seen.append(
            Seen(
                method=request["method"],
                url=request["url"],
                headers=headers,
                body=request.get("body", ""),
                status=entry["response"]["status"],
            )
        )
    return seen


def _eventually(condition: Callable[[], bool], what: str) -> None:
    deadline = time.monotonic() + TURN_TIMEOUT_S
    while not condition():
        if time.monotonic() > deadline:
            pytest.fail(f"Timed out waiting for {what}")
        time.sleep(0.05)


# ---------------------------------------------------------------- the api


def _kind(event: ServerEvent) -> str:
    """`error:<code>` for errors, the event type otherwise."""
    return f"error:{event.code}" if isinstance(event, ErrorEvent) else event.type


class Conversation:
    """A `/ws/session` client that keeps every frame it receives, as sent and parsed."""

    def __init__(self, ws: WebSocketTestSession) -> None:
        self._ws = ws
        self.frames: list[str] = []
        self.events: list[ServerEvent] = []

    def send(self, event: BaseModel) -> None:
        self._ws.send_text(event.model_dump_json())

    def _receive(self, timeout_s: float) -> bool:
        """One more frame, if one comes within `timeout_s`. The test client's own `receive`
        waits forever, so a missing event would hang the run instead of failing the test."""
        frames = self._ws._send_rx

        async def receive() -> Message | None:
            with anyio.move_on_after(timeout_s):
                return await frames.receive()
            return None

        message = self._ws.portal.call(receive)
        if message is None:
            return False
        if message["type"] == "websocket.close":
            pytest.fail(f"The api closed the session; it had sent {self.kinds()}")
        text: str = message["text"]  # no voice: binary frames never come
        self.frames.append(text)
        self.events.append(SERVER_EVENT.validate_json(text))
        return True

    def until(self, done: Callable[[Sequence[ServerEvent]], bool], what: str) -> None:
        deadline = time.monotonic() + TURN_TIMEOUT_S
        while not done(self.events):
            left = deadline - time.monotonic()
            if left <= 0 or not self._receive(left):
                pytest.fail(f"No {what} within {TURN_TIMEOUT_S} s; the api sent {self.kinds()}")

    def turn(self, text: str, *, until: set[str]) -> list[ServerEvent]:
        """Type `text`; this turn's events, up to when an event of every kind in `until` came
        (kinds as `_kind` names them)."""
        start = len(self.events)
        self.send(InputText(text=text))
        self.until(lambda events: until <= {_kind(e) for e in events[start:]}, str(sorted(until)))
        return self.events[start:]

    def drain(self) -> None:
        """Every frame that still comes, until the socket is quiet for `QUIET_S`."""
        while self._receive(QUIET_S):
            pass

    def kinds(self) -> list[str]:
        return [_kind(event) for event in self.events]

    @property
    def ready(self) -> SessionReady:
        ready = self.events[0]
        assert isinstance(ready, SessionReady)
        return ready


class Api:
    """The real api over HTTP and WebSocket. Keeps every HTTP response, to search for keys."""

    def __init__(self, client: TestClient, wiremock: WireMock) -> None:
        self._client = client
        self._wiremock = wiremock
        self.responses: list[httpx2.Response] = []

    def _keep(self, response: httpx2.Response) -> httpx2.Response:
        self.responses.append(response)
        return response

    def view(self) -> LlmSettingsView:
        return _view(self._keep(self._client.get("/v1/llm/settings")))

    def register(
        self, mocked: Mocked, *, api_key: str | None = None, base_url: str | None = None
    ) -> str:
        """Register `mocked` with its own key and URL, unless others are given; its id."""
        body = {
            "name": mocked.name,
            "kind": mocked.kind,
            "base_url": base_url or mocked.base_url(self._wiremock),
            "api_key": api_key or mocked.key,
        }
        view = _view(self._keep(self._client.post("/v1/llm/providers", json=body)))
        return next(provider.id for provider in view.providers if provider.name == mocked.name)

    def move(self, provider_id: str, mocked: Mocked, base_url: str) -> None:
        """Give a provider a new URL and no new key."""
        body = {"name": mocked.name, "base_url": base_url, "api_key": None}
        _view(self._keep(self._client.put(f"/v1/llm/providers/{provider_id}", json=body)))

    def assign(self, task: LlmTask, provider_id: str, model: str) -> None:
        body = {"provider_id": provider_id, "model": model}
        _view(self._keep(self._client.put(f"/v1/llm/tasks/{task}", json=body)))

    def models(self, provider_id: str) -> httpx2.Response:
        return self._keep(self._client.get(f"/v1/llm/providers/{provider_id}/models"))

    def list_models(
        self,
        kind: ProviderKind,
        base_url: str,
        *,
        api_key: str | None = None,
        provider_id: str | None = None,
    ) -> httpx2.Response:
        """`POST /v1/llm/models`: a connection that may not be saved."""
        body = {"kind": kind, "base_url": base_url, "api_key": api_key, "provider_id": provider_id}
        return self._keep(self._client.post("/v1/llm/models", json=body))

    def test(self, provider_id: str, model: str) -> ConnectionTestResult:
        body = {"provider_id": provider_id, "model": model}
        response = self._keep(self._client.post("/v1/llm/test", json=body))
        assert response.status_code == httpx2.codes.OK, response.text
        return ConnectionTestResult.model_validate_json(response.content)

    @contextmanager
    def conversation(self) -> Iterator[Conversation]:
        """A started session: `session.start` sent, `session.ready` received."""
        with self._client.websocket_connect("/ws/session") as ws:
            session = Conversation(ws)
            session.send(SessionStart())
            session.until(lambda events: len(events) > 0, "session.ready")
            yield session
            session.send(SessionEnd())


def _view(response: httpx2.Response) -> LlmSettingsView:
    assert response.status_code == httpx2.codes.OK, response.text
    return LlmSettingsView.model_validate_json(response.content)


def _models(response: httpx2.Response) -> list[str]:
    assert response.status_code == httpx2.codes.OK, response.text
    return ModelList.model_validate_json(response.content).models


def _start(start_api: StartApi, wiremock: WireMock) -> Api:
    """The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the
    mock: nothing it calls leaves the test."""
    client = start_api(
        {
            "VT_LLM_PROVIDER": ENVIRONMENT.kind,
            "VT_LLM_BASE_URL": ENVIRONMENT.base_url(wiremock),
            "VT_LLM_MODEL": ENVIRONMENT_MODEL,
            "VT_LLM_API_KEY": ENVIRONMENT.key,
            "VT_STT_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_TTS_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_STT_GPU_BASE_URL": f"{wiremock.base_url}/speech-gpu/v1",
        }
    )
    return Api(client, wiremock)


# ---------------------------------------------------------------- tests


@pytest.mark.containers
def test_each_task_reaches_its_own_provider_and_model(
    wiremock: WireMock, start_api: StartApi
) -> None:
    for mocked in (ANTHROPIC, OPENAI):
        mocked.refuses_other_keys(wiremock)
    ANTHROPIC.serves(wiremock, "m-conv", REPLY)
    OPENAI.serves(wiremock, "m-corr", json.dumps(CORRECTION))
    api = _start(start_api, wiremock)
    api.assign("conversation", api.register(ANTHROPIC), "m-conv")
    api.assign("corrections", api.register(OPENAI), "m-corr")

    with api.conversation() as session:
        events = session.turn(LEARNER_SAID, until={"turn.metrics", "correction"})
    # Once the conversation is over, the note-taker asks the Notes task, and asks again when the
    # answer is no JSON: how many of its requests have come by now is down to timing.
    _eventually(lambda: any(seen.task == "notes" for seen in _journal(wiremock)), "the note-taker")

    assert (session.ready.provider, session.ready.model) == (ANTHROPIC.name, "m-conv")
    [reply] = [event for event in events if isinstance(event, AssistantTextDone)]
    assert reply.text == REPLY
    [correction] = [event for event in events if isinstance(event, Correction)]
    assert correction.corrected == CORRECTION["corrected"]
    assert [item.suggestion for item in correction.items] == ["went"]
    journal = _journal(wiremock)
    chats = [(seen.task, seen.path, seen.model) for seen in journal if seen.task != "notes"]
    assert sorted(chats) == [
        ("conversation", "/anthropic/v1/messages", "m-conv"),
        ("corrections", "/openai/v1/chat/completions", "m-corr"),
    ]
    # Notes has no assignment: it follows the conversation ("Same as conversation").
    notes = {(seen.path, seen.model) for seen in journal if seen.task == "notes"}
    assert notes == {("/anthropic/v1/messages", "m-conv")}


STRAY_VARIABLES = {
    "OPENAI_API_KEY": "stray" * 3 + "0001",
    "OPENAI_ADMIN_KEY": "stray" * 3 + "0002",
    "OPENAI_ORG_ID": "stray" * 3 + "0003",
    "OPENAI_PROJECT_ID": "stray" * 3 + "0004",
    "ANTHROPIC_API_KEY": "stray" * 3 + "0005",
    "ANTHROPIC_AUTH_TOKEN": "stray" * 3 + "0006",
}
"""What the SDKs read from the environment when they are not given a value: nothing sends
them, since the settings screen is the single source of what reaches a provider."""

SECRETS: Mapping[str, str] = {
    **{mocked.key: mocked.owner for mocked in (ENVIRONMENT, CUSTOM, *REGISTERED)},
    **{value: f"${name}" for name, value in STRAY_VARIABLES.items()},
}
"""Every secret in play, and whose it is."""


@pytest.mark.containers
def test_keys_go_only_to_their_own_url(
    wiremock: WireMock, start_api: StartApi, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Every request the api makes, through every path that sends a key, carries only the key
    of the server it reaches, or none. A URL change without a new key drops the key, and a
    saved key is never reused for another preset or URL."""
    for name, value in STRAY_VARIABLES.items():
        monkeypatch.setenv(name, value)
    for mocked in (ENVIRONMENT, CUSTOM, *REGISTERED):
        mocked.refuses_other_keys(wiremock)
        mocked.serves(wiremock, f"m-{mocked.owner}", REPLY)
        mocked.serves(wiremock, f"m-{mocked.owner}-corrections", json.dumps(CORRECTION))
        mocked.lists(wiremock, [f"m-{mocked.owner}"])
    api = _start(start_api, wiremock)
    ids = {ENVIRONMENT.owner: ENVIRONMENT_PROVIDER_ID} | {
        mocked.owner: api.register(mocked) for mocked in (CUSTOM, *REGISTERED)
    }
    elsewhere = f"{wiremock.base_url}/elsewhere"

    # Model lists and connection tests, for every provider.
    for owner, provider_id in ids.items():
        api.models(provider_id)
        api.test(provider_id, f"m-{owner}")
    # A key is reused for its own provider's preset and URL only.
    for mocked in REGISTERED:
        api.list_models(mocked.kind, mocked.base_url(wiremock), provider_id=ids[mocked.owner])
        api.list_models(mocked.kind, elsewhere + mocked.root, provider_id=ids[mocked.owner])
    api.list_models(
        "anthropic_compatible", ANTHROPIC.base_url(wiremock), provider_id=ids["anthropic"]
    )
    # A provider moved to another URL without a new key has no key there.
    api.move(ids["custom"], CUSTOM, f"{wiremock.base_url}/moved/v1")
    api.models(ids["custom"])
    api.test(ids["custom"], "m-custom")
    # Conversations, with every provider on a task.
    for conversation, corrections in ((ANTHROPIC, OPENAI), (OLLAMA, ENVIRONMENT)):
        api.assign("conversation", ids[conversation.owner], f"m-{conversation.owner}")
        api.assign("corrections", ids[corrections.owner], f"m-{corrections.owner}-corrections")
        with api.conversation() as session:
            session.turn(LEARNER_SAID, until={"turn.metrics", "correction"})

    journal = _journal(wiremock)
    misdirected = [
        (seen.method, seen.path, whose)
        for seen in journal
        for secret, whose in SECRETS.items()
        if secret in " ".join([seen.url, seen.body, *seen.headers.values()])
        and whose != seen.prefix
    ]
    assert misdirected == []
    unknown = [
        (seen.method, seen.path)
        for seen in journal
        for credential in seen.credentials
        if credential not in SECRETS and credential != NO_KEY
    ]
    assert unknown == []
    # Not vacuous: each key reached its own server; the moved provider, the other URLs and the
    # other preset (`anthropic_compatible` at Anthropic's URL) got no key.
    with_own_key = {
        seen.prefix for seen in journal if seen.credentials and seen.status == httpx2.codes.OK
    }
    assert with_own_key >= {"environment", "openai", "anthropic", "ollama", "custom"}
    without_key = {seen.prefix for seen in journal if set(seen.credentials) <= {NO_KEY}}
    assert without_key == {"moved", "elsewhere", "anthropic"}
    tasks = {(seen.task, seen.prefix) for seen in journal if seen.method == "POST"}
    assert {("conversation", "anthropic"), ("corrections", "openai")} <= tasks
    assert {("conversation", "ollama"), ("corrections", "environment")} <= tasks


LISTS: Mapping[str, list[str]] = {
    "environment": ["m-env-small", "m-env"],
    "openai": ["gpt-mock-b", "gpt-mock-a"],
    "anthropic": ["claude-mock-b", "claude-mock-a"],
    "ollama": ["qwen-mock:0.5b", "llama-mock:1b"],
}


@pytest.mark.containers
def test_model_lists_come_from_the_right_provider(wiremock: WireMock, start_api: StartApi) -> None:
    """Saved providers (with their saved key) and unsaved connections (with the key typed) list
    their own server's models, each through its protocol's model list."""
    for mocked in (ENVIRONMENT, *REGISTERED):
        mocked.refuses_other_keys(wiremock)
        mocked.lists(wiremock, LISTS[mocked.owner])
    api = _start(start_api, wiremock)
    ids = {ENVIRONMENT.owner: ENVIRONMENT_PROVIDER_ID} | {
        mocked.owner: api.register(mocked) for mocked in REGISTERED
    }

    saved = {owner: _models(api.models(provider_id)) for owner, provider_id in ids.items()}
    unsaved = {
        mocked.owner: _models(
            api.list_models(mocked.kind, mocked.base_url(wiremock), api_key=mocked.key)
        )
        for mocked in REGISTERED
    }

    expected = {owner: sorted(models) for owner, models in LISTS.items()}
    assert saved == expected
    assert unsaved == {owner: expected[owner] for owner in ("openai", "anthropic", "ollama")}
    asked = {(seen.method, seen.path, seen.status) for seen in _journal(wiremock)}
    assert asked == {
        ("GET", "/environment/v1/models", 200),
        ("GET", "/openai/v1/models", 200),
        ("GET", "/anthropic/v1/models", 200),
        ("GET", "/ollama/api/tags", 200),
    }


@pytest.mark.containers
@pytest.mark.parametrize("mocked", REGISTERED, ids=lambda mocked: mocked.owner)
@pytest.mark.parametrize("reason", ["auth", "not_found", "rate_limited", "connection"])
def test_provider_errors_map_to_reasons(
    wiremock: WireMock, start_api: StartApi, mocked: Mocked, reason: str
) -> None:
    """Through `POST /v1/llm/test`: 401 is `auth`, 404 `not_found`, 429 `rate_limited`, and a
    refused connection `connection`, on every protocol. A failed test is a result, not an
    error."""
    mocked.refuses_other_keys(wiremock)
    mocked.fails(wiremock, 404, "model m-404 not found", model="m-404")
    mocked.fails(wiremock, 429, "too many requests", model="m-429")
    api = _start(start_api, wiremock)
    refused = _refused_url() + mocked.root
    statuses = {"auth": 401, "not_found": 404, "rate_limited": 429}

    match reason:
        case "auth":
            result = api.test(api.register(mocked, api_key=WRONG_KEY), "m-any")
        case "not_found":
            result = api.test(api.register(mocked), "m-404")
        case "rate_limited":
            result = api.test(api.register(mocked), "m-429")
        case _:
            result = api.test(api.register(mocked, base_url=refused), "m-any")

    assert result.ok is False
    assert (result.reply, result.latency_ms) == (None, None)
    answered = {(seen.path, seen.status) for seen in _journal(wiremock)}
    if reason == "connection":
        assert result.error is not None
        assert result.error.startswith(f"Could not connect to {refused}")
        assert answered == set()
    else:
        assert result.error == REASON_MESSAGES[reason]
        assert answered == {(mocked.chat_path, statuses[reason])}


@pytest.mark.containers
def test_corrections_401_sends_corrections_failed_once(
    wiremock: WireMock, start_api: StartApi
) -> None:
    """Corrections run on a provider whose key is refused. Over two turns, the conversation
    replies both times, corrections are asked both times, and the learner is told once."""
    for mocked in (ANTHROPIC, OPENAI):
        mocked.refuses_other_keys(wiremock)
    ANTHROPIC.serves(wiremock, "m-conv", REPLY)
    OPENAI.serves(wiremock, "m-corr", json.dumps(CORRECTION))  # never reached: wrong key
    api = _start(start_api, wiremock)
    api.assign("conversation", api.register(ANTHROPIC), "m-conv")
    api.assign("corrections", api.register(OPENAI, api_key=WRONG_KEY), "m-corr")

    def corrections_asked() -> list[tuple[str | None, int]]:
        return [(seen.model, seen.status) for seen in _journal(wiremock) if seen.prefix == "openai"]

    with api.conversation() as session:
        session.turn(LEARNER_SAID, until={"turn.metrics", "error:corrections_failed"})
        session.turn("Yesterday I go to the cinema", until={"turn.metrics"})
        _eventually(lambda: len(corrections_asked()) == 2, "the second turn's corrections")
        session.drain()

    errors = [
        (event.code, event.message) for event in session.events if isinstance(event, ErrorEvent)
    ]
    assert errors == [("corrections_failed", CORRECTIONS_FAILED)]
    replies = [event.text for event in session.events if isinstance(event, AssistantTextDone)]
    assert replies == [REPLY, REPLY]
    assert not any(isinstance(event, Correction) for event in session.events)
    assert corrections_asked() == [("m-corr", 401), ("m-corr", 401)]


@pytest.mark.containers
@pytest.mark.parametrize("status", [400, 500])
def test_a_provider_echoing_the_key_never_gets_it_out(
    wiremock: WireMock, start_api: StartApi, caplog: pytest.LogCaptureFixture, status: int
) -> None:
    """Every provider repeats the key it was sent in its error body, as some proxies do. The
    errors still reach the user, with the key replaced, through connection tests, model lists
    (saved and typed in), both tasks of a conversation, and the log."""
    caplog.set_level(logging.DEBUG)
    echoing = (ENVIRONMENT, *REGISTERED)
    for mocked in echoing:
        mocked.fails(wiremock, status, f"Invalid API key provided: {mocked.key}")
    api = _start(start_api, wiremock)
    ids = {ENVIRONMENT.owner: ENVIRONMENT_PROVIDER_ID} | {
        mocked.owner: api.register(mocked) for mocked in REGISTERED
    }

    tests = {owner: api.test(provider_id, "m-any") for owner, provider_id in ids.items()}
    lists = [api.models(provider_id) for provider_id in ids.values()]
    lists += [
        api.list_models(mocked.kind, mocked.base_url(wiremock), api_key=mocked.key)
        for mocked in REGISTERED
    ]
    sessions = []
    for conversation, corrections in ((ANTHROPIC, OPENAI), (OLLAMA, ENVIRONMENT)):
        api.assign("conversation", ids[conversation.owner], "m-conv")
        api.assign("corrections", ids[corrections.owner], "m-corr")
        with api.conversation() as session:
            session.turn(LEARNER_SAID, until={"error:llm_failed", "error:corrections_failed"})
        sessions.append(session)
    api.view()

    places = {
        **{
            f"REST {index}: {r.request.method} {r.request.url.path} {r.status_code}": (
                f"{r.headers}\n{r.text}"
            )
            for index, r in enumerate(api.responses)
        },
        **{
            f"WebSocket session {number}, frame {index}": frame
            for number, session in enumerate(sessions)
            for index, frame in enumerate(session.frames)
        },
        **{
            f"log record {index}: {record.name} {record.levelname}": caplog.handler.format(record)
            for index, record in enumerate(caplog.records)
        },
    }
    leaks = [
        (place, mocked.owner)
        for place, text in places.items()
        for mocked in echoing
        if mocked.key in text
    ]
    assert leaks == []
    # Not vacuous: the provider's own words, key replaced, reached the user everywhere.
    redacted = {owner: not r.ok and "[API key]" in (r.error or "") for owner, r in tests.items()}
    assert redacted == dict.fromkeys(ids, True)
    assert [(r.status_code, "[API key]" in r.text) for r in lists] == [(502, True)] * 7
    failures = [
        event.code
        for session in sessions
        for event in session.events
        if isinstance(event, ErrorEvent) and "[API key]" in event.message
    ]
    assert sorted(failures) == [
        "corrections_failed",
        "corrections_failed",
        "llm_failed",
        "llm_failed",
    ]
    assert any("[API key]" in record.getMessage() for record in caplog.records)
