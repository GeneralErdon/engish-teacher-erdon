"""The chat adapters against canned provider responses (`httpx2.MockTransport`, no network)."""

import json
from collections.abc import AsyncIterator, Callable

import httpx2
import pytest
from pydantic import SecretStr

from vt_api.adapters.chat_factory import NO_KEY, HidingChatModelFactory, SdkChatModelFactory
from vt_api.domain.llm import ChatMessage, ProviderConfig, ProviderError
from vt_contracts.llm import ProviderKind

type Handler = Callable[[httpx2.Request], httpx2.Response]

CONVERSATION = (
    ChatMessage("system", "You are an English teacher."),
    ChatMessage("user", "Hi!"),
    ChatMessage("assistant", "Hello! How are you?"),
    ChatMessage("user", "Fine, thanks."),
)


class Provider:
    """A fake provider: answers with `handler` and records every request."""

    def __init__(self) -> None:
        self.requests: list[httpx2.Request] = []
        self.handler: Handler = lambda _request: httpx2.Response(500)

    def __call__(self, request: httpx2.Request) -> httpx2.Response:
        self.requests.append(request)
        return self.handler(request)

    @property
    def last_json(self) -> dict[str, object]:
        body: dict[str, object] = json.loads(self.requests[-1].content)
        return body


@pytest.fixture
def provider() -> Provider:
    return Provider()


@pytest.fixture
async def factory(provider: Provider) -> AsyncIterator[SdkChatModelFactory]:
    transport = httpx2.MockTransport(provider)
    factory = SdkChatModelFactory(
        openai_http=httpx2.AsyncClient(transport=transport),
        anthropic_http=httpx2.AsyncClient(transport=transport),
        max_retries=0,
    )
    yield factory
    await factory.aclose()


def _config(kind: ProviderKind, base_url: str, key: str = "sk-test") -> ProviderConfig:
    return ProviderConfig(kind, base_url, "the-model", SecretStr(key))


def _sse(events: list[tuple[str | None, object]]) -> httpx2.Response:
    lines = []
    for event, data in events:
        if event:
            lines.append(f"event: {event}")
        lines.append(f"data: {data if isinstance(data, str) else json.dumps(data)}")
        lines.append("")
    body = "\n".join(lines) + "\n"
    return httpx2.Response(200, text=body, headers={"content-type": "text/event-stream"})


def _openai_chunk(delta: dict[str, str], finish: str | None = None) -> dict[str, object]:
    return {
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "the-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }


async def _collect(stream: AsyncIterator[str]) -> str:
    return "".join([chunk async for chunk in stream])


# ---------------------------------------------------------------- Chat Completions


async def test_openai_streams_text(factory: SdkChatModelFactory, provider: Provider) -> None:
    provider.handler = lambda _request: _sse(
        [
            (None, _openai_chunk({"role": "assistant", "content": "Great"})),
            (None, _openai_chunk({"content": " to hear!"})),
            (None, {**_openai_chunk({}, "stop"), "choices": []}),  # usage-only chunk
            (None, _openai_chunk({}, "stop")),
            (None, "[DONE]"),
        ]
    )
    model = factory(_config("openai", "https://api.openai.com/v1"))

    reply = await _collect(model.stream(CONVERSATION, max_tokens=50))

    assert reply == "Great to hear!"
    request = provider.requests[-1]
    assert str(request.url) == "https://api.openai.com/v1/chat/completions"
    assert request.headers["authorization"] == "Bearer sk-test"
    body = provider.last_json
    assert body["model"] == "the-model"
    assert body["max_tokens"] == 50
    assert [m["role"] for m in body["messages"]] == ["system", "user", "assistant", "user"]  # type: ignore[attr-defined]


async def test_openai_leaves_the_token_limit_to_the_provider(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    provider.handler = lambda _request: _sse([(None, "[DONE]")])

    await _collect(factory(_config("gemini", "https://g.example/openai")).stream(CONVERSATION))

    assert "max_tokens" not in provider.last_json


async def test_gemini_model_ids_lose_their_prefix(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    provider.handler = lambda _request: httpx2.Response(
        200,
        json={
            "object": "list",
            "data": [
                {"id": "models/gemini-3.8-flash", "object": "model", "created": 0, "owned_by": "g"},
                {"id": "gemini-3.8-flash", "object": "model", "created": 0, "owned_by": "g"},
                {"id": "embedding-001", "object": "model", "created": 0, "owned_by": "g"},
            ],
        },
    )

    models = await factory(_config("gemini", "https://g.example/openai")).list_models()

    assert models == ["embedding-001", "gemini-3.8-flash"]


@pytest.mark.parametrize(
    ("status", "reason"),
    [
        (401, "auth"),
        (403, "auth"),
        (404, "not_found"),
        (429, "rate_limited"),
        (400, "bad_request"),
        (503, "unavailable"),
    ],
)
async def test_openai_http_errors_become_provider_errors(
    factory: SdkChatModelFactory, provider: Provider, status: int, reason: str
) -> None:
    provider.handler = lambda _request: httpx2.Response(
        status, json={"error": {"message": "nope", "type": "x"}}
    )
    model = factory(_config("openai", "https://api.openai.com/v1"))

    with pytest.raises(ProviderError) as streaming:
        await _collect(model.stream(CONVERSATION))
    with pytest.raises(ProviderError) as listing:
        await model.list_models()

    assert streaming.value.reason == listing.value.reason == reason
    assert "sk-test" not in streaming.value.message


@pytest.mark.parametrize(
    ("failure", "message"),
    [
        (httpx2.ConnectError("refused"), "Could not connect to http://localhost:8080/v1."),
        (httpx2.ReadTimeout("slow"), "http://localhost:8080/v1 did not answer in time."),
    ],
)
async def test_openai_network_failures(
    factory: SdkChatModelFactory, provider: Provider, failure: Exception, message: str
) -> None:
    def fail(_request: httpx2.Request) -> httpx2.Response:
        raise failure

    provider.handler = fail
    model = factory(_config("openai_compatible", "http://localhost:8080/v1", key=""))

    with pytest.raises(ProviderError) as error:
        await _collect(model.stream(CONVERSATION))

    assert error.value.reason == "connection"
    assert error.value.message == message


async def test_never_falls_back_to_credentials_from_the_environment(
    factory: SdkChatModelFactory, provider: Provider, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("OPENAI_API_KEY", "env-key")
    monkeypatch.setenv("OPENAI_ORG_ID", "org-env")
    monkeypatch.setenv("OPENAI_PROJECT_ID", "proj-env")
    provider.handler = lambda _request: httpx2.Response(200, json={"object": "list", "data": []})

    await factory(_config("openai_compatible", "http://lmstudio:1234/v1", key="")).list_models()

    headers = provider.requests[-1].headers
    assert headers["authorization"] == f"Bearer {NO_KEY}"
    assert "openai-organization" not in headers
    assert "openai-project" not in headers


# ---------------------------------------------------------------- Ollama


@pytest.mark.parametrize("base_url", ["https://ollama.com", "https://ollama.com/v1"])
async def test_ollama_chats_under_v1_and_lists_tags(
    factory: SdkChatModelFactory, provider: Provider, base_url: str
) -> None:
    def handler(request: httpx2.Request) -> httpx2.Response:
        if request.url.path == "/api/tags":
            models = [{"name": "gpt-oss:120b", "size": 1}, {"name": "gemma4:31b", "size": 2}]
            return httpx2.Response(200, json={"models": models})
        return _sse([(None, _openai_chunk({"content": "Hi"})), (None, "[DONE]")])

    provider.handler = handler
    model = factory(_config("ollama_cloud", base_url))

    assert await model.list_models() == ["gemma4:31b", "gpt-oss:120b"]
    assert str(provider.requests[-1].url) == "https://ollama.com/api/tags"
    assert provider.requests[-1].headers["authorization"] == "Bearer sk-test"

    assert await _collect(model.stream(CONVERSATION)) == "Hi"
    assert str(provider.requests[-1].url) == "https://ollama.com/v1/chat/completions"


async def test_ollama_tag_errors(factory: SdkChatModelFactory, provider: Provider) -> None:
    provider.handler = lambda _request: httpx2.Response(401, text="unauthorized")

    with pytest.raises(ProviderError) as error:
        await factory(_config("ollama_cloud", "https://ollama.com")).list_models()

    assert error.value.reason == "auth"


@pytest.mark.parametrize(
    ("failure", "message"),
    [
        (httpx2.ConnectError("refused"), "Could not connect to http://localhost:11434."),
        (httpx2.ConnectTimeout("slow"), "http://localhost:11434 did not answer in time."),
    ],
)
async def test_ollama_tag_network_failures(
    factory: SdkChatModelFactory, provider: Provider, failure: Exception, message: str
) -> None:
    def fail(_request: httpx2.Request) -> httpx2.Response:
        raise failure

    provider.handler = fail

    with pytest.raises(ProviderError) as error:
        await factory(_config("ollama", "http://localhost:11434", key="")).list_models()

    assert error.value.message == message


# ---------------------------------------------------------------- Anthropic Messages

_MESSAGE_START = {
    "type": "message_start",
    "message": {
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": "the-model",
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    },
}


def _anthropic_reply() -> httpx2.Response:
    return _sse(
        [
            ("message_start", _MESSAGE_START),
            (
                "content_block_start",
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""},
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "The learner is fine."},
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "content_block_start",
                {
                    "type": "content_block_start",
                    "index": 1,
                    "content_block": {"type": "text", "text": ""},
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 1,
                    "delta": {"type": "text_delta", "text": "Glad"},
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 1,
                    "delta": {"type": "text_delta", "text": " to hear it."},
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 1}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": 12},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


async def test_anthropic_streams_only_the_text(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    provider.handler = lambda _request: _anthropic_reply()

    reply = await _collect(
        factory(_config("anthropic", "https://api.anthropic.com")).stream(CONVERSATION)
    )

    assert reply == "Glad to hear it."
    request = provider.requests[-1]
    assert str(request.url) == "https://api.anthropic.com/v1/messages"
    assert request.headers["x-api-key"] == "sk-test"
    body = provider.last_json
    assert body["system"] == "You are an English teacher."
    assert body["max_tokens"] == 1024
    assert [m["role"] for m in body["messages"]] == ["user", "assistant", "user"]  # type: ignore[attr-defined]


async def test_anthropic_without_a_system_prompt(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    provider.handler = lambda _request: _anthropic_reply()
    model = factory(_config("anthropic_compatible", "https://proxy.example/anthropic", key=""))

    await _collect(model.stream([ChatMessage("user", "Hi")], max_tokens=64))

    assert "system" not in provider.last_json
    assert provider.last_json["max_tokens"] == 64
    assert provider.requests[-1].headers["x-api-key"] == NO_KEY


async def test_anthropic_lists_models(factory: SdkChatModelFactory, provider: Provider) -> None:
    provider.handler = lambda _request: httpx2.Response(
        200,
        json={
            "data": [
                {
                    "id": model_id,
                    "type": "model",
                    "display_name": model_id,
                    "created_at": "2026-01-01T00:00:00Z",
                }
                for model_id in ("claude-sonnet-5-5", "claude-haiku-5-5")
            ],
            "has_more": False,
            "first_id": "claude-sonnet-5-5",
            "last_id": "claude-haiku-5-5",
        },
    )

    models = await factory(_config("anthropic", "https://api.anthropic.com")).list_models()

    assert models == ["claude-haiku-5-5", "claude-sonnet-5-5"]


@pytest.mark.parametrize(("status", "reason"), [(401, "auth"), (529, "unavailable")])
async def test_anthropic_http_errors(
    factory: SdkChatModelFactory, provider: Provider, status: int, reason: str
) -> None:
    provider.handler = lambda _request: httpx2.Response(
        status, json={"type": "error", "error": {"type": "x", "message": "nope"}}
    )
    model = factory(_config("anthropic", "https://api.anthropic.com"))

    with pytest.raises(ProviderError) as streaming:
        await _collect(model.stream(CONVERSATION))
    with pytest.raises(ProviderError) as listing:
        await model.list_models()

    assert streaming.value.reason == listing.value.reason == reason


@pytest.mark.parametrize(
    ("failure", "message"),
    [
        (httpx2.ConnectError("refused"), "Could not connect to https://api.anthropic.com."),
        (httpx2.ReadTimeout("slow"), "https://api.anthropic.com did not answer in time."),
    ],
)
async def test_anthropic_network_failures(
    factory: SdkChatModelFactory, provider: Provider, failure: Exception, message: str
) -> None:
    def fail(_request: httpx2.Request) -> httpx2.Response:
        raise failure

    provider.handler = fail

    with pytest.raises(ProviderError) as error:
        await factory(_config("anthropic", "https://api.anthropic.com")).list_models()

    assert error.value.message == message


# ---------------------------------------------------------------- local mode: the router

LOCAL_ROUTER = "http://127.0.0.1:41234/v1"
"""The llama.cpp router of local mode: the "This computer" provider."""
ELSEWHERE = "http://lmstudio:1234/v1"
"""Another OpenAI-compatible server, which may well serve a model called `kokoro`."""
HINT = "Try a smaller local model in Settings → Language model."


@pytest.fixture
async def local_factory(provider: Provider) -> AsyncIterator[SdkChatModelFactory]:
    transport = httpx2.MockTransport(provider)
    factory = SdkChatModelFactory(
        openai_http=httpx2.AsyncClient(transport=transport),
        anthropic_http=httpx2.AsyncClient(transport=transport),
        max_retries=0,
        local_base_url=LOCAL_ROUTER,
    )
    yield factory
    await factory.aclose()


def _listed(*model_ids: str) -> httpx2.Response:
    data = [{"id": i, "object": "model", "created": 0, "owned_by": "llamacpp"} for i in model_ids]
    return httpx2.Response(200, json={"object": "list", "data": data})


def _llama_error(status: int, message: str, kind: str = "server_error") -> httpx2.Response:
    """An error as llama.cpp's server writes it."""
    return httpx2.Response(
        status, json={"error": {"code": status, "message": message, "type": kind}}
    )


async def test_hiding_factory_drops_kokoro_from_the_router_list_only(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    """The router serves the voice too, but it is no chat model: "This computer" does not list
    it. Another server's `kokoro` is its own business."""
    provider.handler = lambda _request: _listed("gemma-3-4b-it", "kokoro", "gemma-3-1b-it")
    hiding = HidingChatModelFactory(factory, LOCAL_ROUTER, frozenset({"kokoro"}))

    router_models = await hiding(_config("openai_compatible", LOCAL_ROUTER)).list_models()
    other_models = await hiding(_config("openai_compatible", ELSEWHERE)).list_models()

    assert router_models == ["gemma-3-1b-it", "gemma-3-4b-it"]
    assert other_models == ["gemma-3-1b-it", "gemma-3-4b-it", "kokoro"]
    assert str(provider.requests[0].url) == f"{LOCAL_ROUTER}/models"


async def test_hiding_factory_passes_chat_through(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    provider.handler = lambda _request: _sse(
        [(None, _openai_chunk({"content": "Hi"})), (None, "[DONE]")]
    )
    hiding = HidingChatModelFactory(factory, LOCAL_ROUTER, frozenset({"kokoro"}))

    reply = await _collect(
        hiding(_config("openai_compatible", LOCAL_ROUTER, key="router-key")).stream(CONVERSATION)
    )

    assert reply == "Hi"
    request = provider.requests[-1]
    assert str(request.url) == f"{LOCAL_ROUTER}/chat/completions"
    assert request.headers["authorization"] == "Bearer router-key"
    assert provider.last_json["model"] == "the-model"


MEMORY_ERRORS = [
    pytest.param("ggml_vulkan: Device memory allocation of size 7516192768 failed.", id="memory"),
    pytest.param(
        "llama_model_load: error loading model: unable to allocate Vulkan0 buffer", id="alloc"
    ),
    pytest.param(
        "error loading model: "
        + "/home/José Pérez/.local/share/voice-tutor/models/" * 6
        + "gemma-3-12b-it-Q4_K_M.gguf: out of device memory",
        id="long-message",  # past what an error message keeps of the body
    ),
]


@pytest.mark.parametrize("message", MEMORY_ERRORS)
async def test_memory_hint_only_for_the_local_router(
    local_factory: SdkChatModelFactory, provider: Provider, message: str
) -> None:
    """Review Focus 3: a local chat model too big for the GPU. The reply's error says to pick a
    smaller one, but only from the local router: another server's memory is not ours to fix."""
    provider.handler = lambda _request: _llama_error(500, message)

    with pytest.raises(ProviderError) as local:
        await _collect(
            local_factory(_config("openai_compatible", LOCAL_ROUTER)).stream(CONVERSATION)
        )
    with pytest.raises(ProviderError) as other:
        await _collect(local_factory(_config("openai_compatible", ELSEWHERE)).stream(CONVERSATION))

    assert local.value.reason == other.value.reason == "unavailable"
    assert local.value.message.endswith(" " + HINT)
    assert local.value.message.removesuffix(" " + HINT) == other.value.message
    assert HINT not in other.value.message


@pytest.mark.parametrize(
    "answer",
    [
        pytest.param(
            lambda _r: _llama_error(401, "Invalid API Key", "authentication_error"), id="401"
        ),
        pytest.param(
            lambda _r: _llama_error(
                400,
                "the request exceeds the available context size, try increasing it",
                "exceed_context_size_error",
            ),
            id="context",
        ),
        pytest.param(lambda _r: _llama_error(500, "an internal error"), id="500"),
    ],
)
async def test_no_memory_hint_for_other_router_errors(
    local_factory: SdkChatModelFactory, provider: Provider, answer: Handler
) -> None:
    provider.handler = answer

    with pytest.raises(ProviderError) as error:
        await _collect(
            local_factory(_config("openai_compatible", LOCAL_ROUTER)).stream(CONVERSATION)
        )

    assert HINT not in error.value.message


async def test_no_memory_hint_without_a_local_router(
    factory: SdkChatModelFactory, provider: Provider
) -> None:
    """Docker's factory knows no local router."""
    provider.handler = lambda _request: _llama_error(500, "out of device memory")

    with pytest.raises(ProviderError) as error:
        await _collect(factory(_config("openai_compatible", LOCAL_ROUTER)).stream(CONVERSATION))

    assert HINT not in error.value.message


async def test_memory_hint_for_the_routers_failed_to_load(
    local_factory: SdkChatModelFactory, provider: Provider
) -> None:
    """What the pinned router (b12556) really answers when a model's instance dies while it
    loads, as a model too big for the GPU does: a 500 that names neither memory nor alloc
    (checked by hand: `/models/load` says success at once, the chat request gets this). The hint
    must come with it, or Review Focus 3 never shows on a real computer."""
    provider.handler = lambda _request: _llama_error(
        500, "model name=gemma-3-12b-it failed to load"
    )

    with pytest.raises(ProviderError) as error:
        await _collect(
            local_factory(_config("openai_compatible", LOCAL_ROUTER)).stream(CONVERSATION)
        )

    assert "failed to load" in error.value.message
    assert error.value.message.endswith(" " + HINT)


async def test_closing_the_factory_closes_its_pools() -> None:
    openai_http, anthropic_http = httpx2.AsyncClient(), httpx2.AsyncClient()
    factory = SdkChatModelFactory(openai_http=openai_http, anthropic_http=anthropic_http)

    await factory.aclose()

    assert openai_http.is_closed
    assert anthropic_http.is_closed
