"""`/v1/llm/*` end to end: real service, adapters and SQL store; providers faked at the HTTP
transport (`httpx2.MockTransport`)."""

import asyncio
import itertools
import json
import logging
import socket
from collections.abc import AsyncIterator, Iterator, Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from unittest.mock import create_autospec

import httpx2
import pytest
from fastapi.testclient import TestClient
from pydantic import SecretStr, TypeAdapter
from sqlalchemy import MetaData, select, text
from v0003_db import build_v0003_database

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.adapters.secret_key import MasterKey, generate, load_master_key
from vt_api.adapters.sql.database import Database, open_database
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository, key_context
from vt_api.config import Settings
from vt_api.container import Container
from vt_api.domain.llm import PROVIDERS, environment_config
from vt_api.main import create_app
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    ConnectionTestResult,
    LlmSettingsView,
    ModelList,
    ProblemDetail,
    ProviderInfo,
    RegisteredProviderView,
    TaskView,
)

ENV_URL = "http://llm:8080/v1"
ENV_MODEL = "gemma-3-4b-it-q4"
OLLAMA_CLOUD_URL = "https://ollama.com"
ANTHROPIC_URL = "https://api.anthropic.com"
OPENAI_URL = "https://api.openai.com/v1"
OLLAMA_CLOUD = {"kind": "ollama_cloud", "base_url": OLLAMA_CLOUD_URL}

# Built, not literals: secret scanners flag key-like literals.
FAKE_KEY = "fake" * 3 + "3456"  # ollama.com's
ANTHROPIC_KEY = "fake" * 3 + "7890"  # api.anthropic.com's
WRONG_KEY = "nope" * 3 + "0000"  # nobody's
KEYS = {"ollama.com": FAKE_KEY, "anthropic": ANTHROPIC_KEY, "wrong": WRONG_KEY}
LONG_KEY = FAKE_KEY + "k" * (501 - len(FAKE_KEY))  # one character over the limit
SPACED_KEY = FAKE_KEY[:8] + " " + FAKE_KEY[8:]  # refused for the space inside

READ_ONLY = (
    "The environment's provider comes from the VT_LLM_* variables and cannot be changed here."
)
REJECTED_KEY = "The provider rejected the API key (HTTP 401)."

ENVIRONMENT_PROVIDER = RegisteredProviderView(
    id=ENVIRONMENT_PROVIDER_ID,
    name="OpenAI-compatible (environment)",
    kind="openai_compatible",
    base_url=ENV_URL,
    api_key_set=False,
    api_key_hint=None,
    from_environment=True,
)
ENVIRONMENT_VIEW = LlmSettingsView(
    source="environment",
    providers=[ENVIRONMENT_PROVIDER],
    tasks=[
        TaskView(
            task="conversation",
            provider_id=ENVIRONMENT_PROVIDER_ID,
            model=ENV_MODEL,
            same_as_conversation=False,
        ),
        TaskView(task="corrections", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="notes", provider_id=None, model=None, same_as_conversation=True),
        TaskView(task="material", provider_id=None, model=None, same_as_conversation=True),
    ],
)
FOLLOWING_NOTES_AND_MATERIAL = ENVIRONMENT_VIEW.tasks[2:]
"""Notes and Material, as long as nobody gives them their own provider."""


# ---------------------------------------------------------------- fake providers


def _sse(events: list[tuple[str | None, object]]) -> httpx2.Response:
    lines = []
    for event, data in events:
        if event:
            lines.append(f"event: {event}")
        lines.append(f"data: {data if isinstance(data, str) else json.dumps(data)}")
        lines.append("")
    body = "\n".join(lines) + "\n"
    return httpx2.Response(200, text=body, headers={"content-type": "text/event-stream"})


def _chat_completion(model: str, text: str) -> httpx2.Response:
    chunk = {
        "id": "c",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": model,
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}],
    }
    return _sse([(None, chunk), (None, "[DONE]")])


def _ollama_cloud(request: httpx2.Request) -> httpx2.Response:
    """ollama.com: needs its key, lists models at /api/tags, chats over /v1."""
    if request.headers.get("authorization") != f"Bearer {FAKE_KEY}":
        return httpx2.Response(401, json={"error": "unauthorized"})
    if request.url.path == "/api/tags":
        return httpx2.Response(200, json={"models": [{"name": "gpt-oss:120b"}]})
    return _chat_completion("gpt-oss:120b", "Hello, learner!")


def _anthropic(request: httpx2.Request) -> httpx2.Response:
    """api.anthropic.com: needs its key (`x-api-key`), lists models, streams Messages."""
    if request.headers.get("x-api-key") != ANTHROPIC_KEY:
        error = {"type": "authentication_error", "message": "invalid x-api-key"}
        return httpx2.Response(401, json={"type": "error", "error": error})
    if request.url.path == "/v1/models":
        models = ["claude-sonnet-5-5", "claude-haiku-5-5"]
        return httpx2.Response(
            200,
            json={
                "data": [
                    {
                        "id": model_id,
                        "type": "model",
                        "display_name": model_id,
                        "created_at": "2026-01-01T00:00:00Z",
                    }
                    for model_id in models
                ],
                "has_more": False,
                "first_id": models[0],
                "last_id": models[-1],
            },
        )
    message: dict[str, Any] = {
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": "claude-sonnet-5-5",
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    }
    return _sse(
        [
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
                    "delta": {"type": "text_delta", "text": "Glad to hear it."},
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": 4},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


def _llama_cpp(request: httpx2.Request) -> httpx2.Response:
    """The environment's llama.cpp at llm:8080: no key."""
    if request.url.path == "/v1/models":
        model = {"id": ENV_MODEL, "object": "model", "created": 0, "owned_by": "llamacpp"}
        return httpx2.Response(200, json={"object": "list", "data": [model]})
    return _chat_completion(ENV_MODEL, "Hi from llama.cpp!")


def _echoes_the_key(request: httpx2.Request, status: int) -> httpx2.Response:
    """A provider that quotes the key it was sent in its error body (some proxies do)."""
    key = request.headers.get("x-api-key") or request.headers.get("authorization", "")
    message = f"Invalid API key provided: {key}"
    if request.url.path == "/api/tags":  # Ollama's model list: read as plain text
        return httpx2.Response(status, text=message)
    if request.headers.get("x-api-key") is not None:  # the Messages API
        error = {"type": "invalid_request_error", "message": message}
        return httpx2.Response(status, json={"type": "error", "error": error})
    error = {"message": message, "type": "invalid_request_error", "code": "invalid_api_key"}
    return httpx2.Response(status, json={"error": error})


class FakeProviders:
    """Every provider the tests reach, by host; records every request.

    `<status>.echo.example` answers every request with `<status>` and the key it was sent."""

    def __init__(self) -> None:
        self.requests: list[httpx2.Request] = []

    def __call__(self, request: httpx2.Request) -> httpx2.Response:
        self.requests.append(request)
        match request.url.host:
            case "ollama.com":
                return _ollama_cloud(request)
            case "api.anthropic.com":
                return _anthropic(request)
            case "llm":
                return _llama_cpp(request)
            case host if host.endswith(".echo.example"):
                return _echoes_the_key(request, int(host.split(".", 1)[0]))
            case _:
                return httpx2.Response(404)

    def keys_by_host(self) -> set[tuple[str, str]]:
        """Which key went to which server."""
        return {
            (
                request.url.host,
                request.headers.get("x-api-key")
                or request.headers.get("authorization", "").removeprefix("Bearer "),
            )
            for request in self.requests
        }


# ---------------------------------------------------------------- fixtures


@pytest.fixture
def providers() -> FakeProviders:
    return FakeProviders()


@pytest.fixture
def chat_models(providers: FakeProviders) -> SdkChatModelFactory:
    transport = httpx2.MockTransport(providers)
    return SdkChatModelFactory(
        openai_http=httpx2.AsyncClient(transport=transport),
        anthropic_http=httpx2.AsyncClient(transport=transport),
        max_retries=0,
    )


@pytest.fixture
def container(
    database: Database, chat_models: SdkChatModelFactory, learner_service: LearnerService
) -> Container:
    environment = environment_config(
        kind="openai_compatible", base_url=ENV_URL, model=ENV_MODEL, api_key=SecretStr("")
    )
    counter = itertools.count(1)
    return Container(
        llm=LlmService(
            repository=SqlLlmConfigRepository(database),
            chat_models=chat_models,
            environment=environment,
            new_id=lambda: f"p{next(counter)}",
        ),
        learner=learner_service,
        speech=create_autospec(SpeechService, instance=True),
        notebook=create_autospec(NotebookService, instance=True),
        library=create_autospec(LibraryService, instance=True),
    )


@pytest.fixture
async def client(
    container: Container, chat_models: SdkChatModelFactory
) -> AsyncIterator[httpx2.AsyncClient]:
    app = create_app(Settings(_env_file=None), container=container)
    async with httpx2.AsyncClient(
        transport=httpx2.ASGITransport(app=app), base_url="http://test"
    ) as client:
        yield client
    await chat_models.aclose()


def _view(response: httpx2.Response) -> LlmSettingsView:
    assert response.status_code == 200
    return LlmSettingsView.model_validate_json(response.content)


async def _register(
    client: httpx2.AsyncClient,
    name: str,
    kind: str,
    base_url: str,
    api_key: str | None = None,
) -> LlmSettingsView:
    body = {"name": name, "kind": kind, "base_url": base_url, "api_key": api_key}
    return _view(await client.post("/v1/llm/providers", json=body))


async def _assign(
    client: httpx2.AsyncClient, task: str, provider_id: str, model: str
) -> LlmSettingsView:
    body = {"provider_id": provider_id, "model": model}
    return _view(await client.put(f"/v1/llm/tasks/{task}", json=body))


async def _settings(client: httpx2.AsyncClient) -> LlmSettingsView:
    return _view(await client.get("/v1/llm/settings"))


# ---------------------------------------------------------------- presets and settings


async def test_presets_route_replaces_providers_catalogue(client: httpx2.AsyncClient) -> None:
    response = await client.get("/v1/llm/presets")

    assert response.status_code == 200
    presets = TypeAdapter(list[ProviderInfo]).validate_json(response.content)
    assert len(presets) == 7
    assert [p.kind for p in presets] == list(PROVIDERS)
    # The old catalogue route is gone: /providers only registers.
    assert (await client.get("/v1/llm/providers")).status_code == 405


async def test_settings_start_from_the_environment(client: httpx2.AsyncClient) -> None:
    assert await _settings(client) == ENVIRONMENT_VIEW


# ---------------------------------------------------------------- providers and tasks


async def test_register_two_providers_and_assign_tasks(
    client: httpx2.AsyncClient, providers: FakeProviders
) -> None:
    await _register(client, "Anthropic at work", "anthropic", ANTHROPIC_URL, ANTHROPIC_KEY)
    registered = await _register(client, "Ollama Cloud", "ollama_cloud", OLLAMA_CLOUD_URL, FAKE_KEY)

    assert registered.source == "saved"
    assert registered.providers == [
        ENVIRONMENT_PROVIDER,
        RegisteredProviderView(
            id="p1",
            name="Anthropic at work",
            kind="anthropic",
            base_url=ANTHROPIC_URL,
            api_key_set=True,
            api_key_hint="…7890",
            from_environment=False,
        ),
        RegisteredProviderView(
            id="p2",
            name="Ollama Cloud",
            kind="ollama_cloud",
            base_url=OLLAMA_CLOUD_URL,
            api_key_set=True,
            api_key_hint="…3456",
            from_environment=False,
        ),
    ]

    await _assign(client, "conversation", "p1", "claude-sonnet-5-5")
    assigned = await _assign(client, "corrections", "p2", "gpt-oss:120b")

    assert assigned.tasks == [
        TaskView(
            task="conversation",
            provider_id="p1",
            model="claude-sonnet-5-5",
            same_as_conversation=False,
        ),
        TaskView(
            task="corrections", provider_id="p2", model="gpt-oss:120b", same_as_conversation=False
        ),
        *FOLLOWING_NOTES_AND_MATERIAL,
    ]
    assert await _settings(client) == assigned

    # Each provider answers a test with its own saved key, and no key reaches another server.
    for provider_id, model, reply in [
        ("p1", "claude-sonnet-5-5", "Glad to hear it."),
        ("p2", "gpt-oss:120b", "Hello, learner!"),
    ]:
        response = await client.post(
            "/v1/llm/test", json={"provider_id": provider_id, "model": model}
        )
        result = ConnectionTestResult.model_validate_json(response.content)
        assert (result.ok, result.reply) == (True, reply)
    assert providers.keys_by_host() == {
        ("api.anthropic.com", ANTHROPIC_KEY),
        ("ollama.com", FAKE_KEY),
    }


async def test_configure_ollama_cloud_from_scratch(client: httpx2.AsyncClient) -> None:
    """The settings screen's flow: check the typed key, register the provider, test it, give it
    the conversation, then list its models again without sending the key."""
    checked = await client.post("/v1/llm/models", json={**OLLAMA_CLOUD, "api_key": FAKE_KEY})
    assert ModelList.model_validate_json(checked.content).models == ["gpt-oss:120b"]

    registered = await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    assert registered.providers[-1].api_key_hint == "…3456"

    test = await client.post("/v1/llm/test", json={"provider_id": "p1", "model": "gpt-oss:120b"})
    result = ConnectionTestResult.model_validate_json(test.content)
    assert (result.ok, result.reply) == (True, "Hello, learner!")

    saved = await _assign(client, "conversation", "p1", "gpt-oss:120b")
    assert saved.tasks[0] == TaskView(
        task="conversation", provider_id="p1", model="gpt-oss:120b", same_as_conversation=False
    )

    # The edit form reuses the saved key for the same provider and URL, and only for it.
    again = await client.post("/v1/llm/models", json={**OLLAMA_CLOUD, "provider_id": "p1"})
    anonymous = await client.post("/v1/llm/models", json=OLLAMA_CLOUD)
    assert again.status_code == 200
    assert anonymous.status_code == 502
    assert await _settings(client) == saved


async def test_a_provider_that_needs_a_key_cannot_be_saved_without_one(
    client: httpx2.AsyncClient,
) -> None:
    response = await client.post("/v1/llm/providers", json={"name": "Cloud", **OLLAMA_CLOUD})

    assert response.status_code == 422
    assert response.json() == {"detail": "Ollama Cloud needs an API key."}
    assert await _settings(client) == ENVIRONMENT_VIEW


async def test_duplicate_names_are_422(client: httpx2.AsyncClient) -> None:
    await _register(client, "Home llama", "openai_compatible", "http://home:8080/v1")

    response = await client.post(
        "/v1/llm/providers",
        json={"name": " home LLAMA ", "kind": "openai_compatible", "base_url": "http://lan:1/v1"},
    )

    assert response.status_code == 422
    assert response.json() == {"detail": "A provider named home LLAMA already exists."}


async def test_update_provider_drops_the_key_on_a_new_url(client: httpx2.AsyncClient) -> None:
    await _register(client, "Router", "openai_compatible", "https://router.example/v1", FAKE_KEY)
    await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)

    moved = await client.put(
        "/v1/llm/providers/p1", json={"name": "Home", "base_url": "http://home:8080/v1"}
    )
    refused = await client.put(
        "/v1/llm/providers/p2", json={"name": "Ollama Cloud", "base_url": "https://ollama.example"}
    )

    assert _view(moved).providers[1] == RegisteredProviderView(
        id="p1",
        name="Home",
        kind="openai_compatible",
        base_url="http://home:8080/v1",
        api_key_set=False,
        api_key_hint=None,
        from_environment=False,
    )
    assert refused.status_code == 422
    assert refused.json() == {"detail": "Ollama Cloud needs an API key."}


async def test_conversation_cannot_follow_itself(client: httpx2.AsyncClient) -> None:
    response = await client.put("/v1/llm/tasks/conversation", json={"same_as_conversation": True})

    assert response.status_code == 422
    assert response.json() == {"detail": "Conversation needs its own provider and model."}


async def test_delete_in_use_is_409_with_tasks(client: httpx2.AsyncClient) -> None:
    await _register(client, "Spare", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    await _assign(client, "corrections", "p1", "gpt-oss:120b")

    refused = await client.delete("/v1/llm/providers/p1")

    assert refused.status_code == 409
    assert refused.json() == {
        "detail": "Spare is used by Corrections: choose another provider for it first.",
        "tasks": ["corrections"],
    }
    assert [p.id for p in (await _settings(client)).providers] == [ENVIRONMENT_PROVIDER_ID, "p1"]

    await _assign(client, "conversation", "p1", "gpt-oss:120b")
    both = await client.delete("/v1/llm/providers/p1")

    assert both.status_code == 409
    assert both.json() == {
        "detail": (
            "Spare is used by Conversation and Corrections: choose another provider for them first."
        ),
        "tasks": ["conversation", "corrections"],
    }

    await _assign(client, "conversation", ENVIRONMENT_PROVIDER_ID, ENV_MODEL)
    await client.put("/v1/llm/tasks/corrections", json={"same_as_conversation": True})
    deleted = _view(await client.delete("/v1/llm/providers/p1"))

    assert [p.id for p in deleted.providers] == [ENVIRONMENT_PROVIDER_ID]


async def test_notes_and_material_get_their_own_provider_and_follow_again(
    client: httpx2.AsyncClient,
) -> None:
    await _register(client, "Spare", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    await _assign(client, "notes", "p1", "gpt-oss:120b")
    assigned = await _assign(client, "material", "p1", "gpt-oss:120b")

    assert assigned.tasks[2:] == [
        TaskView(task="notes", provider_id="p1", model="gpt-oss:120b", same_as_conversation=False),
        TaskView(
            task="material", provider_id="p1", model="gpt-oss:120b", same_as_conversation=False
        ),
    ]
    # Read back from the database: the new tasks' rows need no migration.
    assert await _settings(client) == assigned
    refused = await client.delete("/v1/llm/providers/p1")
    assert refused.status_code == 409
    assert refused.json() == {
        "detail": "Spare is used by Notes and Material: choose another provider for them first.",
        "tasks": ["notes", "material"],
    }

    for task in ("notes", "material"):
        response = await client.put(f"/v1/llm/tasks/{task}", json={"same_as_conversation": True})
        assert response.status_code == 200
    assert (await _settings(client)).tasks[2:] == FOLLOWING_NOTES_AND_MATERIAL


async def test_environment_provider_edits_are_422(client: httpx2.AsyncClient) -> None:
    """Read-only, never 409 (the conversation uses it), 404 or 500."""
    update = await client.put(
        f"/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}",
        json={"name": "Mine now", "base_url": "http://elsewhere:8080/v1", "api_key": FAKE_KEY},
    )
    delete = await client.delete(f"/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}")

    for response in (update, delete):
        assert response.status_code == 422
        assert response.json() == {"detail": READ_ONLY}
    assert await _settings(client) == ENVIRONMENT_VIEW


async def test_unknown_provider_is_404(client: httpx2.AsyncClient) -> None:
    calls: list[tuple[str, str, dict[str, Any] | None]] = [
        ("PUT", "/v1/llm/providers/nope", {"name": "Nope", "base_url": "http://nope.example"}),
        ("DELETE", "/v1/llm/providers/nope", None),
        ("GET", "/v1/llm/providers/nope/models", None),
        ("PUT", "/v1/llm/tasks/corrections", {"provider_id": "nope", "model": "m"}),
        ("POST", "/v1/llm/test", {"provider_id": "nope", "model": "m"}),
    ]

    for method, url, body in calls:
        response = await client.request(method, url, json=body)

        assert (method, url, response.status_code) == (method, url, 404)
        assert response.json() == {"detail": "No provider with id nope."}
    assert await _settings(client) == ENVIRONMENT_VIEW


async def test_reset_forgets_saved_settings(client: httpx2.AsyncClient) -> None:
    await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    await _assign(client, "conversation", "p1", "gpt-oss:120b")

    reset = _view(await client.delete("/v1/llm/settings"))

    assert reset == ENVIRONMENT_VIEW
    assert await _settings(client) == ENVIRONMENT_VIEW
    assert (await client.get("/v1/llm/providers/p1/models")).status_code == 404
    reused = await client.post("/v1/llm/models", json={**OLLAMA_CLOUD, "provider_id": "p1"})
    assert reused.status_code == 502


# ---------------------------------------------------------------- model lists and tests


async def test_provider_models_lists_from_the_saved_connection(
    client: httpx2.AsyncClient, providers: FakeProviders
) -> None:
    await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    await _register(client, "Anthropic at work", "anthropic", ANTHROPIC_URL, ANTHROPIC_KEY)
    await _register(client, "Old key", **OLLAMA_CLOUD, api_key=WRONG_KEY)

    cloud = await client.get("/v1/llm/providers/p1/models")

    assert ModelList.model_validate_json(cloud.content).models == ["gpt-oss:120b"]
    request = providers.requests[-1]
    assert str(request.url) == f"{OLLAMA_CLOUD_URL}/api/tags"
    assert request.headers["authorization"] == f"Bearer {FAKE_KEY}"

    anthropic = await client.get("/v1/llm/providers/p2/models")
    environment = await client.get(f"/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}/models")
    rejected = await client.get("/v1/llm/providers/p3/models")

    assert ModelList.model_validate_json(anthropic.content).models == [
        "claude-haiku-5-5",
        "claude-sonnet-5-5",
    ]
    assert ModelList.model_validate_json(environment.content).models == [ENV_MODEL]
    assert rejected.status_code == 502
    assert rejected.json() == {"detail": REJECTED_KEY}


async def test_provider_failures(client: httpx2.AsyncClient) -> None:
    models = await client.post("/v1/llm/models", json={**OLLAMA_CLOUD, "api_key": WRONG_KEY})

    assert models.status_code == 502
    assert ProblemDetail.model_validate_json(models.content).detail == REJECTED_KEY

    await _register(client, "Old key", **OLLAMA_CLOUD, api_key=WRONG_KEY)
    test = await client.post("/v1/llm/test", json={"provider_id": "p1", "model": "gpt-oss:120b"})

    assert test.status_code == 200
    assert ConnectionTestResult.model_validate_json(test.content) == ConnectionTestResult(
        ok=False, error=REJECTED_KEY
    )


async def test_no_response_contains_a_key(client: httpx2.AsyncClient) -> None:
    """Every route, with keys in the bodies, succeeding and failing."""
    ollama = {"name": "Ollama Cloud", **OLLAMA_CLOUD, "api_key": FAKE_KEY}
    duplicate = {**ollama, "name": " ollama cloud "}
    anthropic = {"name": "Anthropic at work", "kind": "anthropic", "base_url": ANTHROPIC_URL}
    rename = {"name": "Anthropic", "base_url": ANTHROPIC_URL}
    environment = {"name": "Env", "base_url": ENV_URL, "api_key": FAKE_KEY}
    sonnet = {"provider_id": "p2", "model": "claude-sonnet-5-5"}
    gpt_oss = {"provider_id": "p1", "model": "gpt-oss:120b"}
    calls: list[tuple[str, str, dict[str, Any] | None, int]] = [
        ("GET", "/v1/llm/presets", None, 200),
        ("GET", "/v1/llm/settings", None, 200),
        ("POST", "/v1/llm/models", {**OLLAMA_CLOUD, "api_key": FAKE_KEY}, 200),
        ("POST", "/v1/llm/models", {**OLLAMA_CLOUD, "api_key": WRONG_KEY}, 502),
        ("POST", "/v1/llm/providers", ollama, 200),
        ("POST", "/v1/llm/providers", {**anthropic, "api_key": ANTHROPIC_KEY}, 200),
        ("POST", "/v1/llm/providers", duplicate, 422),
        ("PUT", "/v1/llm/providers/p2", rename, 200),
        ("PUT", "/v1/llm/providers/p2", {**rename, "api_key": ANTHROPIC_KEY}, 200),
        ("PUT", f"/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}", environment, 422),
        ("POST", "/v1/llm/models", {**OLLAMA_CLOUD, "provider_id": "p1"}, 200),
        ("GET", "/v1/llm/providers/p1/models", None, 200),
        ("GET", "/v1/llm/providers/p2/models", None, 200),
        ("PUT", "/v1/llm/tasks/conversation", sonnet, 200),
        ("PUT", "/v1/llm/tasks/corrections", gpt_oss, 200),
        ("POST", "/v1/llm/test", gpt_oss, 200),
        ("POST", "/v1/llm/test", sonnet, 200),
        ("DELETE", "/v1/llm/providers/p1", None, 409),
        ("GET", "/v1/llm/settings", None, 200),
        ("DELETE", "/v1/llm/settings", None, 200),
    ]

    texts: list[str] = []
    for method, url, body, expected in calls:
        response = await client.request(method, url, json=body)
        assert (method, url, response.status_code) == (method, url, expected)
        texts.append(response.text)

    assert "…3456" in texts[-2]  # the settings name the keys by their hints only
    leaks = [  # by name: a failure must not print the key either
        (method, url, name)
        for (method, url, _, _), text in zip(calls, texts, strict=True)
        for name, key in KEYS.items()
        if key in text
    ]
    assert leaks == []


async def test_invalid_bodies_are_rejected(client: httpx2.AsyncClient) -> None:
    models = await client.post("/v1/llm/models", json={"kind": "ollama", "base_url": "nope"})
    blank = await client.post(
        "/v1/llm/providers", json={"name": "   ", "kind": "ollama", "base_url": OLLAMA_CLOUD_URL}
    )
    half = await client.put("/v1/llm/tasks/corrections", json={"provider_id": "p1"})

    assert [models.status_code, blank.status_code, half.status_code] == [422, 422, 422]


# ---------------------------------------------------------------- wiring and schema


def test_lifespan_keeps_an_injected_container(container: Container) -> None:
    app = create_app(Settings(_env_file=None), container=container)

    with TestClient(app) as client:
        assert client.get("/v1/llm/settings").status_code == 200
        assert app.state.container is container


def test_schema_documents_the_error_bodies() -> None:
    paths = create_app(Settings(_env_file=None)).openapi()["paths"]

    def body(path: str, method: str, status: str) -> object:
        schema: object = paths[path][method]["responses"][status]["content"]["application/json"][
            "schema"
        ]
        return schema

    problem = {"$ref": "#/components/schemas/ProblemDetail"}
    assert body("/v1/llm/providers/{provider_id}", "delete", "409") == {
        "$ref": "#/components/schemas/ProviderInUse"
    }
    for path, method in [
        ("/v1/llm/providers/{provider_id}", "put"),
        ("/v1/llm/providers/{provider_id}", "delete"),
        ("/v1/llm/providers/{provider_id}/models", "get"),
        ("/v1/llm/tasks/{task}", "put"),
        ("/v1/llm/test", "post"),
    ]:
        assert body(path, method, "404") == problem
    assert body("/v1/llm/providers/{provider_id}/models", "get", "502") == problem
    assert body("/v1/llm/models", "post", "502") == problem


# ---------------------------------------------------------------- 422 bodies never echo the input

INVALID_BODIES = [
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY},
        [["body", "name"]],
        id="create-without-a-name",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL, "api_key": LONG_KEY},
        [["body", "api_key"]],
        id="create-with-a-501-character-key",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL, "api_key": SPACED_KEY},
        [["body", "api_key"]],
        id="create-with-a-space-inside-the-key",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {"name": "OpenAI", "kind": "openai", "base_url": OPENAI_URL, "apiKey": FAKE_KEY},
        [["body", "apiKey"]],
        id="create-with-a-misspelt-key-field",
    ),
    pytest.param(
        "PUT",
        "/v1/llm/providers/p1",
        {"name": "Home", "base_url": "not a url", "api_key": FAKE_KEY},
        [["body", "base_url"]],
        id="update-with-a-bad-url",
    ),
    pytest.param(
        "PUT",
        "/v1/llm/providers/p1",
        {"base_url": "not a url", "api_key": FAKE_KEY},
        [["body", "name"], ["body", "base_url"]],
        id="update-without-a-name-and-a-bad-url",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        {"kind": "openai-ish", "base_url": OPENAI_URL, "api_key": FAKE_KEY},
        [["body", "kind"]],
        id="models-with-a-bad-kind",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        [OPENAI_URL, FAKE_KEY],
        [["body"]],
        id="models-with-a-list-for-a-body",
    ),
]


@pytest.mark.parametrize(("method", "url", "body", "locs"), INVALID_BODIES)
async def test_a_422_never_echoes_the_request(
    client: httpx2.AsyncClient, method: str, url: str, body: object, locs: list[list[str]]
) -> None:
    """FastAPI's default 422 quotes each wrong value (`input`, `ctx`), and for a missing field
    the whole body, key included. The body still says which field is wrong, and why."""
    response = await client.request(method, url, json=body)

    assert response.status_code == 422
    for secret in (FAKE_KEY, FAKE_KEY[8:]):  # [8:]: SPACED_KEY after its space
        assert secret not in response.text
    errors = response.json()["detail"]
    assert [error["loc"] for error in errors] == locs
    for error in errors:
        assert error["msg"]
        assert "input" not in error
        assert "ctx" not in error
    assert await _settings(client) == ENVIRONMENT_VIEW


async def test_an_unknown_task_is_422(client: httpx2.AsyncClient) -> None:
    response = await client.put(
        "/v1/llm/tasks/not-a-task",
        json={"provider_id": ENVIRONMENT_PROVIDER_ID, "model": ENV_MODEL},
    )

    assert response.status_code == 422
    (error,) = response.json()["detail"]
    assert error["loc"] == ["path", "task"]
    assert "input" not in error
    assert await _settings(client) == ENVIRONMENT_VIEW


def _accepts(schema: dict[str, Any], value: object, components: dict[str, Any]) -> bool:
    """Whether `value` fits `schema`: the subset of JSON Schema FastAPI publishes."""
    if "$ref" in schema:
        return _accepts(components[str(schema["$ref"]).rsplit("/", 1)[-1]], value, components)
    if "anyOf" in schema:
        return any(_accepts(branch, value, components) for branch in schema["anyOf"])
    if "oneOf" in schema:
        return sum(_accepts(branch, value, components) for branch in schema["oneOf"]) == 1
    match schema.get("type"):
        case "object":
            if not isinstance(value, dict):
                return False
            properties: dict[str, Any] = schema.get("properties", {})
            if any(name not in value for name in schema.get("required", [])):
                return False
            if schema.get("additionalProperties") is False and set(value) - set(properties):
                return False
            return all(
                _accepts(properties[name], item, components)
                for name, item in value.items()
                if name in properties
            )
        case "array":
            return isinstance(value, list) and all(
                _accepts(schema.get("items", {}), item, components) for item in value
            )
        case "string":
            return isinstance(value, str)
        case "integer":
            return isinstance(value, int) and not isinstance(value, bool)
        case "boolean":
            return isinstance(value, bool)
        case "null":
            return value is None
        case None:
            return True
        case other:
            raise AssertionError(f"schema type {other!r} not handled")


async def test_the_published_422_schema_describes_every_422_body(
    client: httpx2.AsyncClient,
) -> None:
    """Both kinds of 422 a route answers, an invalid change (`{"detail": "..."}`) and a body
    that does not parse (`{"detail": [...]}`), fit the schema the UI's types are made from."""
    await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)
    no_name = {"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY}
    calls: list[tuple[str, str, str, object]] = [
        ("POST", "/v1/llm/providers", "/v1/llm/providers", {"name": "Cloud", **OLLAMA_CLOUD}),
        ("POST", "/v1/llm/providers", "/v1/llm/providers", no_name),
        (
            "PUT",
            "/v1/llm/providers/p1",
            "/v1/llm/providers/{provider_id}",
            {"name": "Ollama Cloud", "base_url": OLLAMA_CLOUD_URL, "api_key": ""},
        ),
        ("PUT", "/v1/llm/providers/p1", "/v1/llm/providers/{provider_id}", {"name": "x"}),
        (
            "DELETE",
            f"/v1/llm/providers/{ENVIRONMENT_PROVIDER_ID}",
            "/v1/llm/providers/{provider_id}",
            None,
        ),
        (
            "PUT",
            "/v1/llm/tasks/conversation",
            "/v1/llm/tasks/{task}",
            {"same_as_conversation": True},
        ),
        (
            "PUT",
            "/v1/llm/tasks/not-a-task",
            "/v1/llm/tasks/{task}",
            {"same_as_conversation": True},
        ),
        ("POST", "/v1/llm/models", "/v1/llm/models", {"kind": "openai-ish"}),
        ("POST", "/v1/llm/test", "/v1/llm/test", {"provider_id": "p1"}),
    ]
    schema = (await client.get("/openapi.json")).json()
    components: dict[str, Any] = schema["components"]["schemas"]

    misfits = []
    for method, url, path, body in calls:
        response = await client.request(method, url, json=body)
        assert (method, url, response.status_code) == (method, url, 422)
        published = schema["paths"][path][method.lower()]["responses"]["422"]
        body_schema = published["content"]["application/json"]["schema"]
        if not _accepts(body_schema, response.json(), components):
            misfits.append((method, path, body_schema, response.json()))
    assert misfits == []


def _properties(schema: dict[str, Any], components: dict[str, Any], seen: set[str]) -> set[str]:
    """Every property name reachable from `schema`."""
    if "$ref" in schema:
        name = str(schema["$ref"]).rsplit("/", 1)[-1]
        if name in seen:
            return set()
        return _properties(components[name], components, seen | {name})
    names = set(schema.get("properties", {}))
    children = [*schema.get("properties", {}).values(), *schema.get("anyOf", [])]
    children += [*schema.get("oneOf", []), *([schema["items"]] if "items" in schema else [])]
    for child in children:
        names |= _properties(child, components, seen)
    return names


def test_the_published_422_schema_promises_no_input() -> None:
    """The UI's generated types must not offer an `input` or `ctx` that never comes."""
    schema = create_app(Settings(_env_file=None)).openapi()
    components: dict[str, Any] = schema["components"]["schemas"]

    promised = {
        (path, method): _properties(
            operation["responses"]["422"]["content"]["application/json"]["schema"],
            components,
            set(),
        )
        & {"input", "ctx"}
        for path, operations in schema["paths"].items()
        if path.startswith("/v1/llm/")
        for method, operation in operations.items()
        if "422" in operation["responses"]
    }
    assert {where: names for where, names in promised.items() if names} == {}


# ---------------------------------------------------------------- keys: whitespace and hints


async def test_a_key_of_only_spaces_is_no_key(
    client: httpx2.AsyncClient, providers: FakeProviders
) -> None:
    created = await client.post(
        "/v1/llm/providers", json={"name": "Cloud", **OLLAMA_CLOUD, "api_key": "   "}
    )

    assert created.status_code == 422
    assert created.json() == {"detail": "Ollama Cloud needs an API key."}

    router = {
        "name": "Router",
        "kind": "openai_compatible",
        "base_url": "https://router.example/v1",
    }
    router_id = (await _register(client, **router, api_key=FAKE_KEY)).providers[-1].id
    cloud_id = (
        (await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)).providers[-1].id
    )

    removed = await client.put(
        f"/v1/llm/providers/{router_id}",
        json={"name": "Router", "base_url": router["base_url"], "api_key": " \t "},
    )
    refused = await client.put(
        f"/v1/llm/providers/{cloud_id}",
        json={"name": "Ollama Cloud", "base_url": OLLAMA_CLOUD_URL, "api_key": "  "},
    )

    router_view = next(p for p in _view(removed).providers if p.id == router_id)
    assert (router_view.api_key_set, router_view.api_key_hint) == (False, None)  # as with ""
    assert refused.status_code == 422
    assert refused.json() == {"detail": "Ollama Cloud needs an API key."}
    cloud_view = next(p for p in (await _settings(client)).providers if p.id == cloud_id)
    assert cloud_view.api_key_set is True  # the refused change kept the saved key

    # On an unsaved connection, spaces mean "send no key", not "reuse the saved one".
    listing = await client.post(
        "/v1/llm/models", json={**OLLAMA_CLOUD, "api_key": "   ", "provider_id": cloud_id}
    )
    assert listing.status_code == 502
    assert providers.requests[-1].headers["authorization"] != f"Bearer {FAKE_KEY}"


async def test_a_pasted_key_is_saved_without_its_surrounding_whitespace(
    client: httpx2.AsyncClient, providers: FakeProviders
) -> None:
    pasted = "  " + FAKE_KEY + "\n"

    checked = await client.post("/v1/llm/models", json={**OLLAMA_CLOUD, "api_key": pasted})
    view = await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=pasted)
    listed = await client.get(f"/v1/llm/providers/{view.providers[-1].id}/models")

    assert checked.status_code == 200
    assert view.providers[-1].api_key_hint == "…3456"
    assert ModelList.model_validate_json(listed.content).models == ["gpt-oss:120b"]
    assert providers.keys_by_host() == {("ollama.com", FAKE_KEY)}


@pytest.mark.parametrize(
    "key",
    [FAKE_KEY + "\u200b", FAKE_KEY[:12] + "\u2019" + FAKE_KEY[13:]],
    ids=["zero-width space", "curly quote"],
)
@pytest.mark.parametrize(
    "connection",
    [OLLAMA_CLOUD, {"kind": "openai", "base_url": OPENAI_URL}],
    ids=["ollama-cloud", "openai"],
)
async def test_a_key_no_header_can_carry_is_an_answer_not_a_crash(
    client: httpx2.AsyncClient, connection: dict[str, str], key: str
) -> None:
    """Pasted keys pick up characters outside ASCII. The HTTP client cannot encode them in a
    header (UnicodeEncodeError, a 500 today): refuse the key (422) or report the failure (502)."""
    response = await client.post("/v1/llm/models", json={**connection, "api_key": key})

    assert response.status_code in {422, 502}
    assert FAKE_KEY[:12] not in response.text


def _key_of_length(length: int) -> str:
    """Upper-case letters that appear nowhere else in a response, so a leak cannot hide."""
    return "".join(chr(ord("A") + (index * 7 + 3) % 26) for index in range(length))


@pytest.mark.parametrize("length", [1, 4, 5, 11, 12, 13, 40, 500])
async def test_the_key_hint_shows_at_most_the_last_four_characters(
    client: httpx2.AsyncClient, length: int
) -> None:
    key = _key_of_length(length)
    response = await client.post(
        "/v1/llm/providers",
        json={
            "name": "Router",
            "kind": "openai_compatible",
            "base_url": "https://router.example/v1",
            "api_key": key,
        },
    )

    (provider,) = [p for p in _view(response).providers if not p.from_environment]
    assert provider.api_key_set is True
    assert provider.api_key_hint == (None if length < 12 else "…" + key[-4:])
    if length >= 5:
        assert key[-5:] not in response.text
        assert key[-5:] not in (await client.get("/v1/llm/settings")).text


# ---------------------------------------------------------------- a provider that echoes the key


@pytest.mark.parametrize("status", [400, 422, 500])
@pytest.mark.parametrize("kind", ["openai_compatible", "anthropic_compatible", "ollama"])
async def test_a_provider_that_echoes_the_key_never_gets_it_into_an_error(
    client: httpx2.AsyncClient, providers: FakeProviders, kind: str, status: int
) -> None:
    base_url = f"https://{status}.echo.example" + ("/v1" if kind == "openai_compatible" else "")
    connection = {"kind": kind, "base_url": base_url, "api_key": FAKE_KEY}

    unsaved = await client.post("/v1/llm/models", json=connection)
    view = await _register(client, "Echo", kind, base_url, FAKE_KEY)
    provider_id = view.providers[-1].id
    saved = await client.get(f"/v1/llm/providers/{provider_id}/models")
    test = await client.post("/v1/llm/test", json={"provider_id": provider_id, "model": "m"})

    echoed = [r for r in providers.requests if r.url.host.endswith(".echo.example")]
    assert len(echoed) == 3
    assert providers.keys_by_host() == {(f"{status}.echo.example", FAKE_KEY)}  # so it echoed it
    assert [unsaved.status_code, saved.status_code, test.status_code] == [502, 502, 200]
    for failed in (unsaved, saved):
        assert ProblemDetail.model_validate_json(failed.content).detail  # still says what failed
    result = ConnectionTestResult.model_validate_json(test.content)
    assert result.ok is False
    assert result.error
    for response in (unsaved, saved, test):
        assert FAKE_KEY not in response.text


# ---------------------------------------------------------------- logs


async def test_no_log_record_carries_a_key(
    client: httpx2.AsyncClient, caplog: pytest.LogCaptureFixture
) -> None:
    """Every failure a key can be part of, logged at any level by any library."""
    caplog.set_level(logging.DEBUG)
    for name in ("vt_api", "openai", "anthropic", "httpx", "httpx2", "httpcore", "fastapi"):
        caplog.set_level(logging.DEBUG, logger=name)
    echo = {"kind": "openai_compatible", "base_url": "https://500.echo.example/v1"}
    old_key = (await _register(client, "Old key", **OLLAMA_CLOUD, api_key=WRONG_KEY)).providers
    echoing = (await _register(client, "Echo", **echo, api_key=ANTHROPIC_KEY)).providers
    old_key_id, echo_id = old_key[-1].id, echoing[-1].id
    rename = {"name": "Old key", "base_url": OLLAMA_CLOUD_URL}
    no_name = {"kind": "openai", "base_url": OPENAI_URL, "api_key": FAKE_KEY}
    calls: list[tuple[str, str, object]] = [
        ("POST", "/v1/llm/providers", no_name),
        ("POST", "/v1/llm/providers", {"name": "x", **OLLAMA_CLOUD, "api_key": LONG_KEY}),
        ("POST", "/v1/llm/providers", {"name": "x", **OLLAMA_CLOUD, "api_key": SPACED_KEY}),
        ("POST", "/v1/llm/models", {**OLLAMA_CLOUD, "api_key": WRONG_KEY}),
        ("POST", "/v1/llm/models", {**echo, "api_key": ANTHROPIC_KEY}),
        ("GET", f"/v1/llm/providers/{old_key_id}/models", None),
        ("GET", f"/v1/llm/providers/{echo_id}/models", None),
        ("POST", "/v1/llm/test", {"provider_id": old_key_id, "model": "gpt-oss:120b"}),
        ("POST", "/v1/llm/test", {"provider_id": echo_id, "model": "m"}),
        ("PUT", f"/v1/llm/providers/{old_key_id}", {**rename, "api_key": ""}),
    ]
    for method, url, body in calls:
        response = await client.request(method, url, json=body)
        assert response.status_code in {200, 422, 502}, (method, url)

    assert caplog.records  # the levels above did let records through
    formatter = logging.Formatter("%(name)s %(levelname)s %(message)s")
    leaks = [
        (record.name, record.levelname, name)
        for record in caplog.records
        for text in (formatter.format(record), repr(vars(record)))
        for name, key in {**KEYS, "long": LONG_KEY, "spaced": FAKE_KEY[8:]}.items()
        if key in text
    ]
    assert leaks == []


# ---------------------------------------------------------------- concurrency and saving


async def test_two_providers_added_at_once_are_both_kept(client: httpx2.AsyncClient) -> None:
    home = {"name": "Home", "kind": "ollama", "base_url": "http://home:11434"}
    office = {"name": "Office", "kind": "ollama", "base_url": "http://office:11434"}

    responses = await asyncio.gather(
        client.post("/v1/llm/providers", json=home),
        client.post("/v1/llm/providers", json=office),
    )

    assert [response.status_code for response in responses] == [200, 200]
    names = sorted(p.name for p in (await _settings(client)).providers)
    assert names == ["Home", "Office", "OpenAI-compatible (environment)"]


async def test_two_changes_at_once_are_both_kept(client: httpx2.AsyncClient) -> None:
    """A provider added while a task changes: neither change overwrites the other."""
    home = {"name": "Home", "kind": "ollama", "base_url": "http://home:11434"}
    corrections = {"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "small-model"}

    added, assigned = await asyncio.gather(
        client.post("/v1/llm/providers", json=home),
        client.put("/v1/llm/tasks/corrections", json=corrections),
    )

    assert [added.status_code, assigned.status_code] == [200, 200]
    settings = await _settings(client)
    assert [p.name for p in settings.providers][1:] == ["Home"]
    assert settings.tasks[1] == TaskView(
        task="corrections",
        provider_id=ENVIRONMENT_PROVIDER_ID,
        model="small-model",
        same_as_conversation=False,
    )


async def test_two_providers_with_one_name_at_once_keep_one(client: httpx2.AsyncClient) -> None:
    """The second sees the first: one is saved, the other is a duplicate (422)."""
    home = {"kind": "ollama", "base_url": "http://home:11434"}

    responses = await asyncio.gather(
        client.post("/v1/llm/providers", json={"name": "Home", **home}),
        client.post("/v1/llm/providers", json={"name": " home ", **home}),
    )

    assert sorted(response.status_code for response in responses) == [200, 422]
    assert [p.name.casefold() for p in (await _settings(client)).providers][1:] == ["home"]


async def test_testing_a_model_never_saved_saves_nothing(
    client: httpx2.AsyncClient, providers: FakeProviders
) -> None:
    """The test runs what is on screen, before saving: it must not save it."""
    untouched = await client.post(
        "/v1/llm/test", json={"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "not-saved-yet"}
    )

    assert ConnectionTestResult.model_validate_json(untouched.content).ok is True
    assert await _settings(client) == ENVIRONMENT_VIEW  # still nothing saved

    provider_id = (
        (await _register(client, "Ollama Cloud", **OLLAMA_CLOUD, api_key=FAKE_KEY)).providers[-1].id
    )
    saved = await _assign(client, "conversation", provider_id, "gpt-oss:120b")
    tried = await client.post(
        "/v1/llm/test", json={"provider_id": provider_id, "model": "never-saved:7b"}
    )

    assert ConnectionTestResult.model_validate_json(tried.content).ok is True
    assert json.loads(providers.requests[-1].content)["model"] == "never-saved:7b"
    assert await _settings(client) == saved


# ---------------------------------------------------------------- what the UI's fake imitates

PRESET_KINDS = (
    "Input should be 'ollama', 'ollama_cloud', 'openai', 'anthropic', 'gemini', "
    "'openai_compatible' or 'anthropic_compatible'"
)
NOT_IN_A_HEADER = (
    "Value error, An API key has no spaces or special characters inside: paste it again."
)


def _issue(loc: list[str | int], msg: str, kind: str) -> dict[str, object]:
    return {"loc": loc, "msg": msg, "type": kind}


IMITATED_REFUSALS = [
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {
            "name": "x",
            "kind": "openai_compatible",
            "base_url": "ftp://x",
            "api_key": f"two {FAKE_KEY}",
            "model": "m",
        },
        [
            _issue(["body", "base_url"], "URL scheme should be 'http' or 'https'", "url_scheme"),
            _issue(["body", "api_key"], NOT_IN_A_HEADER, "value_error"),
            _issue(["body", "model"], "Extra inputs are not permitted", "extra_forbidden"),
        ],
        id="fields-in-order-then-extra-fields",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        {"kind": "openai-ish", "base_url": "http://x.example"},
        [_issue(["body", "kind"], PRESET_KINDS, "literal_error")],
        id="a-preset-outside-the-catalogue",
    ),
    pytest.param(
        "PUT",
        "/v1/llm/tasks/not-a-task",
        {"same_as_conversation": True},
        [
            _issue(
                ["path", "task"],
                "Input should be 'conversation', 'corrections', 'notes' or 'material'",
                "literal_error",
            )
        ],
        id="a-task-that-does-not-exist",
    ),
    pytest.param(
        "PUT",
        "/v1/llm/tasks/corrections",
        {"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "m", "same_as_conversation": None},
        [_issue(["body", "same_as_conversation"], "Input should be a valid boolean", "bool_type")],
        id="same-as-conversation-null",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        {"kind": "openai_compatible", "base_url": "http://x.example", "provider_id": "a" * 41},
        [
            _issue(
                ["body", "provider_id"],
                "String should have at most 40 characters",
                "string_too_long",
            )
        ],
        id="a-provider-id-too-long",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        {"kind": "openai_compatible", "base_url": "http://x.example", "provider_id": ""},
        [
            _issue(
                ["body", "provider_id"],
                "String should have at least 1 character",
                "string_too_short",
            )
        ],
        id="an-empty-provider-id",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {
            "name": "x",
            "kind": "openai_compatible",
            "base_url": "http://x.example",
            "api_key": "k" * 501,
        },
        [
            _issue(
                ["body", "api_key"],
                "Value should have at most 500 items after validation, not 501",
                "too_long",
            )
        ],
        id="a-key-over-500-characters",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        {
            "name": "x",
            "kind": "openai_compatible",
            "base_url": "http://x.example",
            "api_key": f"\ufeff{FAKE_KEY}",
        },
        [_issue(["body", "api_key"], NOT_IN_A_HEADER, "value_error")],
        id="a-key-with-a-byte-order-mark",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        {"kind": "openai_compatible", "base_url": ""},
        [
            _issue(
                ["body", "base_url"], "Input should be a valid URL, input is empty", "url_parsing"
            )
        ],
        id="an-empty-base-url",
    ),
    pytest.param(
        "POST",
        "/v1/llm/providers",
        None,
        [_issue(["body"], "Field required", "missing")],
        id="no-body",
    ),
    pytest.param(
        "POST",
        "/v1/llm/models",
        ["http://x.example"],
        [
            _issue(
                ["body"],
                "Input should be a valid dictionary or object to extract fields from",
                "model_attributes_type",
            )
        ],
        id="a-list-for-a-body",
    ),
    pytest.param(
        "PUT",
        "/v1/llm/tasks/corrections",
        {"extra": 1, "same_as_conversation": None, "model": "", "provider_id": "a" * 41},
        [
            _issue(
                ["body", "provider_id"],
                "String should have at most 40 characters",
                "string_too_long",
            ),
            _issue(
                ["body", "model"], "String should have at least 1 character", "string_too_short"
            ),
            _issue(
                ["body", "same_as_conversation"], "Input should be a valid boolean", "bool_type"
            ),
            _issue(["body", "extra"], "Extra inputs are not permitted", "extra_forbidden"),
        ],
        id="several-issues",
    ),
]


@pytest.mark.parametrize(("method", "url", "body", "issues"), IMITATED_REFUSALS)
async def test_the_ui_fake_imitates_these_refusals(
    client: httpx2.AsyncClient, method: str, url: str, body: object, issues: list[object]
) -> None:
    """`apps/desktop/src/test/fake-api.ts` answers these bodies word for word, and its own test
    pins them there. The UI shows these messages: when one changes here, change the fake too."""
    response = await client.request(method, url, json=body)

    assert (response.status_code, response.json()) == (422, {"detail": issues})
    assert await _settings(client) == ENVIRONMENT_VIEW


async def test_the_ui_fake_imitates_how_names_urls_and_keys_are_read(
    client: httpx2.AsyncClient,
) -> None:
    """As `fake-api.test.ts` "stores names, URLs and keys as the api reads them"."""

    async def add(name: str, base_url: str, api_key: str | None = None) -> httpx2.Response:
        body = {"name": name, "kind": "openai_compatible", "base_url": base_url, "api_key": api_key}
        return await client.post("/v1/llm/providers", json=body)

    def last(response: httpx2.Response) -> RegisteredProviderView:
        return _view(response).providers[-1]

    # URLs as the WHATWG URL standard normalizes them (pydantic's AnyHttpUrl).
    assert last(await add("Home", "HTTP://LocalHost:80/v1/")).base_url == "http://localhost/v1"
    assert last(await add("Short", "http:example.com")).base_url == "http://example.com"
    spaced = last(await add("Spaced", "  http://spaced.example/v1  "))
    assert spaced.base_url == "http://spaced.example/v1"

    # Names lose Unicode White_Space at both ends and are compared under casefold.
    assert last(await add("\u00a0Strasse\u3000", "http://a.example")).name == "Strasse"
    sharp_s = await add("Straße", "http://b.example")
    assert (sharp_s.status_code, sharp_s.json()) == (
        422,
        {"detail": "A provider named Straße already exists."},
    )

    # Lengths count code points: 60 llamas fit, 61 do not.
    assert (await add("🦙" * 60, "http://c.example")).status_code == 200
    too_long = await add("🦙" * 61, "http://d.example")
    assert too_long.json() == {
        "detail": [
            _issue(["body", "name"], "String should have at most 60 characters", "string_too_long")
        ]
    }

    # A key loses what Python's str.strip() takes, U+001F and U+0085 included.
    keyed = last(await add("Keyed", "http://e.example", f"\x1f{FAKE_KEY}\x85"))
    assert (keyed.api_key_set, keyed.api_key_hint) == (True, "…3456")

    # The old catalogue route: the path only registers now.
    old = await client.get("/v1/llm/providers")
    assert (old.status_code, old.json()) == (405, {"detail": "Method Not Allowed"})


# ---------------------------------------------------------------- the production wiring

ENV_SECRET = "envy" * 3 + "1357"  # VT_LLM_API_KEY's, built at run time


@dataclass(frozen=True, slots=True)
class ProductionApi:
    """The api as `vt-api` starts it (`Settings` from `VT_*` alone, `build_container`, the real
    SDK adapters), on a new encrypted database, which the test can open afterwards."""

    database_url: str
    secret_key: str = field(repr=False)
    """`VT_SECRET_KEY`."""
    key_file: Path
    notes_dir: Path
    """`VT_NOTES_DIR`: a conversation's note never lands in the real `/data/notes`."""

    def master(self) -> MasterKey:
        return load_master_key(environment=self.secret_key, key_file=self.key_file, keyring=None)

    def start(self, monkeypatch: pytest.MonkeyPatch, variables: Mapping[str, str]) -> TestClient:
        """Enter the result (`with`) to run the lifespan, which opens the database."""
        defaults = {
            "VT_DATABASE_URL": self.database_url,
            "VT_SECRET_KEY": self.secret_key,
            "VT_SECRET_KEY_FILE": str(self.key_file),
            "VT_KEYRING": "false",
            "VT_NOTES_DIR": str(self.notes_dir),
        }
        for name, value in {**defaults, **variables}.items():
            monkeypatch.setenv(name, value)
        return TestClient(create_app(Settings(_env_file=None)))


@pytest.fixture
def production(tmp_path: Path) -> ProductionApi:
    return ProductionApi(
        database_url=f"sqlite:///{tmp_path}/voice-tutor.db",
        secret_key=generate(),
        key_file=tmp_path / "secret.key",
        notes_dir=tmp_path / "notes",
    )


def _closed_port_url() -> str:
    """A local URL nothing listens on: a provider call there fails at once, and nothing leaves."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
    return f"http://127.0.0.1:{port}/v1"


def _stored_values(database: Database) -> Iterator[tuple[str, object]]:
    """Every value of every row of every table, with where it is."""
    with database.engine.connect() as connection:
        tables = MetaData()
        tables.reflect(connection)
        for table in tables.sorted_tables:
            for row in connection.execute(select(table)).mappings():
                for column, value in row.items():
                    yield f"{table.name}.{column}", value


def test_the_environment_key_never_reaches_the_database(
    production: ProductionApi, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Anti-goal: no new copy of an environment secret in the database. Through the production
    wiring, with `VT_LLM_API_KEY` set: every change the settings screen can make, including the
    one today's code copied the key in (a provider at the environment's own preset and URL,
    saved with the key left empty), and a model list that borrows the environment's key. Then
    every stored row is read, sealed keys opened."""
    env_url = _closed_port_url()
    variables = {
        "VT_LLM_PROVIDER": "openai_compatible",
        "VT_LLM_BASE_URL": env_url,
        "VT_LLM_MODEL": "m-env",
        "VT_LLM_API_KEY": ENV_SECRET,
    }
    same_server = {"name": "Same server", "kind": "openai_compatible", "base_url": env_url}
    with production.start(monkeypatch, variables) as api:
        responses: list[httpx2.Response] = []

        def call(method: str, url: str, body: object = None) -> httpx2.Response:
            responses.append(api.request(method, url, json=body))
            return responses[-1]

        # The environment's own connection, its key borrowed to list models: nothing listens.
        borrowed = {"kind": "openai_compatible", "base_url": env_url, "api_key": None}
        listed = call(
            "POST", "/v1/llm/models", {**borrowed, "provider_id": ENVIRONMENT_PROVIDER_ID}
        )
        same = _view(call("POST", "/v1/llm/providers", {**same_server, "api_key": None}))
        same_id = same.providers[-1].id
        cloud = {"name": "Cloud", **OLLAMA_CLOUD, "api_key": FAKE_KEY}
        call("POST", "/v1/llm/providers", cloud)
        call("PUT", "/v1/llm/tasks/conversation", {"provider_id": same_id, "model": "m-env"})
        call(
            "PUT",
            "/v1/llm/tasks/corrections",
            {"provider_id": ENVIRONMENT_PROVIDER_ID, "model": "m-env"},
        )
        call(
            "PUT",
            f"/v1/llm/providers/{same_id}",
            {"name": "Same server", "base_url": f"{env_url}/", "api_key": None},
        )
        view = _view(call("GET", "/v1/llm/settings"))

    assert listed.status_code == 502
    assert [r.status_code for r in responses[1:]] == [200] * (len(responses) - 1)
    by_id = {provider.id: provider for provider in view.providers}
    assert (by_id[ENVIRONMENT_PROVIDER_ID].api_key_set, by_id[same_id].api_key_set) == (True, False)
    assert not any(ENV_SECRET in response.text for response in responses)

    database = open_database(production.database_url, production.master())
    try:
        with database.engine.connect() as connection:
            rows = connection.execute(text("SELECT id, base_url, api_key FROM llm_providers"))
            sealed = {row.id: (row.base_url, row.api_key) for row in rows}
        opened = {
            provider_id: database.secrets.open(key, key_context(provider_id, base_url))
            for provider_id, (base_url, key) in sealed.items()
            if key is not None
        }
        stored = list(_stored_values(database))
    finally:
        database.close()

    assert ENVIRONMENT_PROVIDER_ID not in sealed  # its row never exists
    assert sealed[same_id][1] is None  # no key was typed for it: none is stored
    assert sorted(opened.values()) == [FAKE_KEY]  # Cloud's, so the keys were read
    copies = [
        where
        for where, value in stored
        if (isinstance(value, str) and ENV_SECRET in value)
        or (isinstance(value, bytes) and ENV_SECRET.encode() in value)
    ]
    assert copies == []


def test_an_empty_v0003_database_starts_on_the_environment(
    production: ProductionApi, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Review Focus 1 through the production wiring: the api starts on a database left at
    revision 0003 with nothing saved, migrates it, and the environment applies."""
    build_v0003_database(production.database_url, production.master())

    with production.start(monkeypatch, {}) as api:
        settings = api.get("/v1/llm/settings")

    assert _view(settings) == ENVIRONMENT_VIEW


def test_the_conversation_on_the_environment_follows_a_new_vt_llm_model(
    production: ProductionApi, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The spec's GPU-offload case through the production wiring: Conversation stays on the
    environment's provider, Corrections go to the cloud. After `VT_LLM_MODEL` changes and the
    api starts again on the same database, the conversation is on the new model, not on the
    one `.env` named when the settings were first saved."""
    cloud = {"name": "Cloud", **OLLAMA_CLOUD, "api_key": FAKE_KEY}
    with production.start(monkeypatch, {"VT_LLM_MODEL": "m-before"}) as api:
        added = _view(api.post("/v1/llm/providers", json=cloud))
        cloud_id = added.providers[-1].id
        before = _view(
            api.put(
                "/v1/llm/tasks/corrections",
                json={"provider_id": cloud_id, "model": "gpt-oss:120b"},
            )
        )

    with production.start(monkeypatch, {"VT_LLM_MODEL": "m-after"}) as api:
        after = _view(api.get("/v1/llm/settings"))

    corrections = TaskView(
        task="corrections", provider_id=cloud_id, model="gpt-oss:120b", same_as_conversation=False
    )
    assert before.tasks == [
        TaskView(
            task="conversation",
            provider_id=ENVIRONMENT_PROVIDER_ID,
            model="m-before",
            same_as_conversation=False,
        ),
        corrections,
        *FOLLOWING_NOTES_AND_MATERIAL,
    ]
    assert after.source == "saved"
    assert after.tasks == [
        TaskView(
            task="conversation",
            provider_id=ENVIRONMENT_PROVIDER_ID,
            model="m-after",
            same_as_conversation=False,
        ),
        corrections,
        *FOLLOWING_NOTES_AND_MATERIAL,
    ]
