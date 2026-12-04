"""Text-to-speech against a fake Speaches, and a fake llama.cpp router (local mode), over
`httpx2.MockTransport`."""

import json
from collections.abc import AsyncIterator, Callable

import httpx2
import openai
import pytest

from vt_api.adapters.openai_tts import OpenAITextToSpeech
from vt_api.domain.llm import ProviderError
from vt_api.domain.speech import KOKORO_ALIAS, LOCAL_VOICE, VoiceChoice

MODEL = "speaches-ai/Kokoro-82M-v1.0-ONNX"
KOKORO = VoiceChoice(MODEL, "af_heart", 0.95)
LOCAL_KOKORO = LOCAL_VOICE.model_id
"""Kokoro on the router: the catalog's id is a repository, the router's name is `kokoro`."""
PIPER = VoiceChoice("speaches-ai/piper-en_US-lessac-medium", "lessac", 1.0, 24000)
type Handler = Callable[[httpx2.Request], httpx2.Response]


class Speaches:
    def __init__(self) -> None:
        self.requests: list[httpx2.Request] = []
        self.handler: Handler = lambda _request: httpx2.Response(500)

    def __call__(self, request: httpx2.Request) -> httpx2.Response:
        self.requests.append(request)
        return self.handler(request)


@pytest.fixture
def speaches() -> Speaches:
    return Speaches()


@pytest.fixture
async def tts(speaches: Speaches) -> AsyncIterator[OpenAITextToSpeech]:
    http = httpx2.AsyncClient(transport=httpx2.MockTransport(speaches))
    client = openai.AsyncOpenAI(
        api_key="none", base_url="http://localhost:8000/v1", http_client=http, max_retries=0
    )
    yield OpenAITextToSpeech(client)
    await http.aclose()


def _streamed(*chunks: bytes) -> httpx2.Response:
    async def body() -> AsyncIterator[bytes]:
        for chunk in chunks:
            yield chunk

    return httpx2.Response(200, content=body(), headers={"content-type": "audio/pcm"})


async def _speak(
    tts: OpenAITextToSpeech, text: str = "Nice!", voice: VoiceChoice = KOKORO
) -> list[bytes]:
    return [chunk async for chunk in tts.synthesize(text, voice)]


async def test_streams_raw_pcm_from_kokoro(tts: OpenAITextToSpeech, speaches: Speaches) -> None:
    speaches.handler = lambda _request: _streamed(b"\x01\x00\x02\x00", b"\x03\x00")

    assert await _speak(tts) == [b"\x01\x00\x02\x00", b"\x03\x00"]

    request = speaches.requests[-1]
    assert str(request.url) == "http://localhost:8000/v1/audio/speech"
    assert json.loads(request.content) == {
        "model": MODEL,
        "voice": "af_heart",
        "input": "Nice!",
        "response_format": "pcm",
        "speed": 0.95,
    }


async def test_piper_asks_for_24k(tts: OpenAITextToSpeech, speaches: Speaches) -> None:
    speaches.handler = lambda _request: _streamed(b"\x01\x00")
    piper = VoiceChoice("speaches-ai/piper-en_US-lessac-medium", "lessac", 1.0, 24000)

    await _speak(tts, voice=piper)
    await _speak(tts)

    with_rate, without_rate = (json.loads(r.content) for r in speaches.requests)
    assert with_rate["sample_rate"] == 24000
    assert "sample_rate" not in without_rate


async def test_never_splits_a_sample(tts: OpenAITextToSpeech, speaches: Speaches) -> None:
    speaches.handler = lambda _request: _streamed(b"\x01", b"\x00\x02", b"\x00\x03\x00")

    chunks = await _speak(tts)

    assert chunks == [b"\x01\x00", b"\x02\x00\x03\x00"]


@pytest.mark.parametrize(
    ("failure", "reason"),
    [
        (lambda _r: httpx2.Response(404, json={"detail": "Model not found"}), "not_found"),
        (lambda _r: (_ for _ in ()).throw(httpx2.ConnectError("refused")), "connection"),
    ],
)
async def test_failures_become_provider_errors(
    tts: OpenAITextToSpeech, speaches: Speaches, failure: Handler, reason: str
) -> None:
    speaches.handler = failure

    with pytest.raises(ProviderError) as error:
        await _speak(tts)

    assert error.value.reason == reason


async def test_status(tts: OpenAITextToSpeech, speaches: Speaches) -> None:
    model = {"id": MODEL, "object": "model", "created": 0, "owned_by": "speaches"}
    speaches.handler = lambda _request: httpx2.Response(
        200, json={"object": "list", "data": [model]}
    )

    status = await tts.status(MODEL)

    assert (status.model, status.model_ready) == (MODEL, True)


# ---------------------------------------------------------------- local mode: the router


@pytest.fixture
async def router_client(speaches: Speaches) -> AsyncIterator[openai.AsyncOpenAI]:
    """The router's OpenAI-compatible routes (`<router>/v1`), answered by the same fake."""
    http = httpx2.AsyncClient(transport=httpx2.MockTransport(speaches))
    yield openai.AsyncOpenAI(
        api_key="router-key", base_url="http://127.0.0.1:41234/v1", http_client=http, max_retries=0
    )
    await http.aclose()


def _local(client: openai.AsyncOpenAI) -> OpenAITextToSpeech:
    """As local mode wires it (spec: "The wiring in local mode" → "The voice")."""
    return OpenAITextToSpeech(
        client,
        extra_body={"stream_format": "audio"},
        speed_factor=1.1,
        model_aliases={LOCAL_KOKORO: KOKORO_ALIAS},
    )


async def test_tts_sends_stream_format_and_scaled_speed(
    router_client: openai.AsyncOpenAI, speaches: Speaches
) -> None:
    """The learner's speed keeps today's meaning: the router's Kokoro gets it scaled. The model
    is the router's name for the catalog's Kokoro."""
    speaches.handler = lambda _request: _streamed(b"\x01\x00\x02\x00", b"\x03\x00")
    tts = _local(router_client)

    chunks = await _speak(tts, voice=VoiceChoice(LOCAL_KOKORO, "af_heart", 0.95))

    assert chunks == [b"\x01\x00\x02\x00", b"\x03\x00"]
    request = speaches.requests[-1]
    assert str(request.url) == "http://127.0.0.1:41234/v1/audio/speech"
    assert request.headers["authorization"] == "Bearer router-key"
    body = json.loads(request.content)
    assert body.pop("speed") == pytest.approx(0.95 * 1.1)  # 1.045
    assert body == {
        "model": KOKORO_ALIAS,
        "voice": "af_heart",
        "input": "Nice!",
        "response_format": "pcm",
        "stream_format": "audio",
    }


async def test_tts_merges_its_extra_body_with_pipers_sample_rate(
    router_client: openai.AsyncOpenAI, speaches: Speaches
) -> None:
    """Both apply to a Piper voice; neither leaks into the next request; a model the aliases do
    not name is sent as it is."""
    speaches.handler = lambda _request: _streamed(b"\x01\x00")
    tts = _local(router_client)

    await _speak(tts, voice=PIPER)
    await _speak(tts, voice=VoiceChoice(LOCAL_KOKORO, "af_heart", 1.0))
    await _speak(tts, voice=PIPER)

    piper, kokoro, piper_again = (json.loads(r.content) for r in speaches.requests)
    assert piper["model"] == PIPER.model
    assert (piper["sample_rate"], piper["stream_format"]) == (24000, "audio")
    assert piper["speed"] == pytest.approx(1.1)
    assert "sample_rate" not in kokoro
    assert kokoro["stream_format"] == "audio"
    assert piper_again == piper


async def test_tts_default_options_send_neither_stream_format_nor_scaled_speed(
    tts: OpenAITextToSpeech, speaches: Speaches
) -> None:
    """Docker's wiring passes none of the options: requests stay as they were."""
    speaches.handler = lambda _request: _streamed(b"\x01\x00")

    await _speak(tts, voice=VoiceChoice(LOCAL_KOKORO, "af_heart", 0.95))

    body = json.loads(speaches.requests[-1].content)
    assert (body["model"], body["speed"]) == (LOCAL_KOKORO, 0.95)
    assert "stream_format" not in body


async def test_tts_status_asks_for_the_routers_name(
    router_client: openai.AsyncOpenAI, speaches: Speaches
) -> None:
    """The router lists its models by alias: Kokoro is ready when `kokoro` is listed."""
    listed = [
        {"id": name, "object": "model", "created": 0, "owned_by": "llamacpp"}
        for name in (KOKORO_ALIAS, "gemma-3-4b-it")
    ]
    speaches.handler = lambda _request: httpx2.Response(
        200, json={"object": "list", "data": listed}
    )

    status = await _local(router_client).status(LOCAL_KOKORO)

    assert (status.reachable, status.model_ready) == (True, True)
    assert str(speaches.requests[-1].url) == "http://127.0.0.1:41234/v1/models"
