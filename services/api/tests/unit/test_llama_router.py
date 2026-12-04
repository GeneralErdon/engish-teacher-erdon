"""The router's adapter (`LlamaRouter`) against a fake `llama-server` in router mode
(`httpx2.MockTransport`), for the tutor's voice in local mode (spec: "The wiring in local mode").

The fake answers as the pinned b12556 does, checked by hand against the real router:
- `GET /props?model=kokoro` lists Kokoro's 54 voices by name, in `voices`; an unknown model is a
  400 `model 'x' not found`;
- `POST /models/load` answers `{"success": true}` at once (the model loads in the background), a
  400 `model is already running` for a model that runs, and a 404 for an unknown one;
- `POST /models/unload` answers a 400 `model is not running` for a model that does not run;
- every route but `/health` needs the key (401 `Invalid API Key`).
"""

import json
from collections.abc import AsyncIterator, Callable
from typing import Any

import httpx2
import pytest

from vt_api.adapters.llama_router import LlamaRouter
from vt_api.domain.llm import ProviderError
from vt_api.domain.speech import KOKORO_ALIAS, LOCAL_VOICE
from vt_contracts.speech import Voice

BASE = "http://127.0.0.1:41234"
"""The router's root, as `EngineSupervisor.base_url("router")` gives it."""
KEY = "router" * 3 + "2468"
"""Built, not a literal: secret scanners flag key-like literals."""
KOKORO = LOCAL_VOICE.model_id
"""The catalog's id for Kokoro, `ggml-org/Kokoro-82M-GGUF`; the router calls it `kokoro`."""
GEMMA = "gemma-3-4b-it"
"""A local chat model's router alias."""

VOICES = [
    "af_heart",
    "af_bella",
    "am_adam",
    "am_michael",
    "bf_emma",
    "bf_isabella",
    "bm_george",
    "bm_lewis",
    "ef_dora",
    "em_alex",
    "ff_siwis",
    "hf_alpha",
    "hm_omega",
    "if_sara",
    "im_nicola",
    "jf_alpha",
    "jm_kumo",
    "pf_dora",
    "pm_alex",
    "zf_xiaobei",
    "zm_yunjian",
]
"""Some of Kokoro's voices, one per language and gender, in the router's order."""

type Handler = Callable[[httpx2.Request], httpx2.Response]


def _error(status: int, message: str, kind: str) -> httpx2.Response:
    """An error as llama.cpp's server writes it."""
    return httpx2.Response(
        status, json={"error": {"code": status, "message": message, "type": kind}}
    )


def _props(model: str) -> dict[str, Any]:
    """`/props` of a model instance: its settings, and Kokoro's voices."""
    return {
        "default_generation_settings": {"params": {"temperature": 0.8}, "n_ctx": 4096},
        "total_slots": 1,
        "model_alias": model,
        "model_path": f"/models/{model}.gguf",
        "voices": VOICES,
    }


class Router:
    """A fake router: answers with `handler` and records every request."""

    def __init__(self) -> None:
        self.requests: list[httpx2.Request] = []
        self.handler: Handler = self.answer

    def __call__(self, request: httpx2.Request) -> httpx2.Response:
        self.requests.append(request)
        return self.handler(request)

    @staticmethod
    def answer(request: httpx2.Request) -> httpx2.Response:
        """The router's answers when every model loads."""
        if request.headers.get("authorization") != f"Bearer {KEY}":
            return _error(401, "Invalid API Key", "authentication_error")
        match request.method, request.url.path:
            case "GET", "/props":
                model = request.url.params.get("model", "")
                if model != KOKORO_ALIAS:
                    return _error(400, f"model '{model}' not found", "invalid_request_error")
                return httpx2.Response(200, json=_props(model))
            case "POST", "/models/load" | "/models/unload":
                return httpx2.Response(200, json={"success": True})
            case _:
                return _error(404, "File Not Found", "not_found_error")

    @property
    def last_json(self) -> dict[str, object]:
        body: dict[str, object] = json.loads(self.requests[-1].content)
        return body


@pytest.fixture
def router() -> Router:
    return Router()


@pytest.fixture
async def http(router: Router) -> AsyncIterator[httpx2.AsyncClient]:
    async with httpx2.AsyncClient(transport=httpx2.MockTransport(router)) as http:
        yield http


@pytest.fixture
def adapter(http: httpx2.AsyncClient) -> LlamaRouter:
    return LlamaRouter(http, BASE, KEY)


def _refused(request: httpx2.Request) -> httpx2.Response:
    raise httpx2.ConnectError("refused", request=request)


def _slow(request: httpx2.Request) -> httpx2.Response:
    raise httpx2.ReadTimeout("slow", request=request)


# ---------------------------------------------------------------- voices


async def test_router_voices_keeps_english_with_accent_and_gender(
    adapter: LlamaRouter, router: Router
) -> None:
    """English only: `a*` American and `b*` British; the second letter is the gender. The ids
    are the names, as Speaches' voices are."""
    voices = await adapter.voices(KOKORO)

    assert voices == [
        Voice(id="af_heart", name="af_heart", accent="american", gender="female"),
        Voice(id="af_bella", name="af_bella", accent="american", gender="female"),
        Voice(id="am_adam", name="am_adam", accent="american", gender="male"),
        Voice(id="am_michael", name="am_michael", accent="american", gender="male"),
        Voice(id="bf_emma", name="bf_emma", accent="british", gender="female"),
        Voice(id="bf_isabella", name="bf_isabella", accent="british", gender="female"),
        Voice(id="bm_george", name="bm_george", accent="british", gender="male"),
        Voice(id="bm_lewis", name="bm_lewis", accent="british", gender="male"),
    ]
    [request] = router.requests
    assert request.method == "GET"
    assert (request.url.host, request.url.port, request.url.path) == ("127.0.0.1", 41234, "/props")
    assert request.url.params["model"] == KOKORO_ALIAS
    assert request.headers["authorization"] == f"Bearer {KEY}"


async def test_router_voices_of_another_model_are_empty(adapter: LlamaRouter) -> None:
    """Speaches' Kokoro, or any id the router does not serve as a voice."""
    assert await adapter.voices("speaches-ai/Kokoro-82M-v1.0-ONNX") == []
    assert await adapter.voices(GEMMA) == []


async def test_router_voices_use_the_aliases_given(
    http: httpx2.AsyncClient, router: Router
) -> None:
    adapter = LlamaRouter(http, BASE, KEY, aliases={"acme/Voice-GGUF": KOKORO_ALIAS})

    voices = await adapter.voices("acme/Voice-GGUF")

    assert voices[0].id == "af_heart"
    assert router.requests[-1].url.params["model"] == KOKORO_ALIAS
    assert await adapter.voices(KOKORO) == []  # the default aliases are replaced


@pytest.mark.parametrize(
    ("handler", "reason"),
    [
        pytest.param(_refused, "connection", id="refused"),
        pytest.param(_slow, "connection", id="timeout"),
        pytest.param(
            lambda _r: _error(401, "Invalid API Key", "authentication_error"), "auth", id="401"
        ),
        pytest.param(
            lambda _r: _error(503, "Loading model", "unavailable_error"), "unavailable", id="503"
        ),
    ],
)
async def test_router_voices_failures_are_provider_errors(
    adapter: LlamaRouter, router: Router, handler: Handler, reason: str
) -> None:
    router.handler = handler

    with pytest.raises(ProviderError) as caught:
        await adapter.voices(KOKORO)

    assert caught.value.reason == reason
    assert KEY not in caught.value.message


async def test_router_voices_that_are_not_json_are_a_provider_error(
    adapter: LlamaRouter, router: Router
) -> None:
    """Never a `ValueError`: the speech service turns only `ProviderError` into no voices."""
    router.handler = lambda _r: httpx2.Response(200, text="<html>not the router</html>")

    with pytest.raises(ProviderError):
        await adapter.voices(KOKORO)


# ---------------------------------------------------------------- the SpeechModelServer role


async def test_router_is_not_speaches_and_reports_nothing_installed(
    adapter: LlamaRouter, router: Router
) -> None:
    """Local mode reads the models folder instead: nothing is asked of the router."""
    assert await adapter.is_speaches() is False
    assert await adapter.installed() == set()
    assert router.requests == []


async def test_router_unload_posts_the_alias(adapter: LlamaRouter, router: Router) -> None:
    await adapter.unload(KOKORO)

    [request] = router.requests
    assert (request.method, str(request.url)) == ("POST", f"{BASE}/models/unload")
    assert router.last_json == {"model": KOKORO_ALIAS}
    assert request.headers["authorization"] == f"Bearer {KEY}"


async def test_router_unload_of_a_model_that_is_not_running_is_fine(
    adapter: LlamaRouter, router: Router
) -> None:
    router.handler = lambda _r: _error(400, "model is not running", "invalid_request_error")

    await adapter.unload(KOKORO)

    assert len(router.requests) == 1


@pytest.mark.parametrize(
    ("handler", "reason"),
    [
        pytest.param(_refused, "connection", id="refused"),
        pytest.param(lambda _r: _error(500, "boom", "server_error"), "unavailable", id="500"),
    ],
)
async def test_router_unload_failure_is_a_provider_error(
    adapter: LlamaRouter, router: Router, handler: Handler, reason: str
) -> None:
    router.handler = handler

    with pytest.raises(ProviderError) as caught:
        await adapter.unload(KOKORO)

    assert caught.value.reason == reason


# ---------------------------------------------------------------- loading a chat model


async def test_router_load_sends_the_key(adapter: LlamaRouter, router: Router) -> None:
    await adapter.load(GEMMA)

    [request] = router.requests
    assert (request.method, str(request.url)) == ("POST", f"{BASE}/models/load")
    assert request.headers["authorization"] == f"Bearer {KEY}"
    assert router.last_json == {"model": GEMMA}


async def test_router_load_of_a_running_model_is_fine(adapter: LlamaRouter, router: Router) -> None:
    """The second conversation on the same model warms it up again: b12556 answers 400."""
    router.handler = lambda _r: _error(400, "model is already running", "invalid_request_error")

    await adapter.load(GEMMA)

    assert len(router.requests) == 1


@pytest.mark.parametrize(
    ("handler", "reason"),
    [
        pytest.param(
            lambda _r: _error(404, "File Not Found", "not_found_error"),
            "not_found",
            id="unknown-alias",
        ),
        pytest.param(
            lambda _r: _error(401, "Invalid API Key", "authentication_error"), "auth", id="401"
        ),
        pytest.param(
            lambda _r: _error(500, "model name=gemma-3-4b-it failed to load", "server_error"),
            "unavailable",
            id="failed-to-load",
        ),
        pytest.param(
            lambda _r: _error(400, f"bad request with key {KEY}", "invalid_request_error"),
            "bad_request",
            id="echoes-the-key",
        ),
        pytest.param(_refused, "connection", id="refused"),
        pytest.param(_slow, "connection", id="timeout"),
    ],
)
async def test_router_load_error_is_provider_error(
    adapter: LlamaRouter, router: Router, handler: Handler, reason: str
) -> None:
    router.handler = handler

    with pytest.raises(ProviderError) as caught:
        await adapter.load(GEMMA)

    assert caught.value.reason == reason
    assert KEY not in caught.value.message
