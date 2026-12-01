"""`/ws/session` end to end: real session, service and adapters; the providers are faked at the
HTTP transport (OpenAI-compatible servers answering with SSE streams, JSON and raw PCM)."""

import asyncio
import json
import logging
from collections.abc import Callable, Coroutine
from pathlib import Path
from unittest.mock import create_autospec

import httpx2
import openai
import pytest
from fastapi.testclient import TestClient
from pydantic import SecretStr
from starlette.testclient import WebSocketTestSession
from starlette.websockets import WebSocketDisconnect

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.adapters.model_files import HfModelFiles
from vt_api.adapters.openai_stt import OpenAISpeechToText
from vt_api.adapters.openai_tts import OpenAITextToSpeech
from vt_api.adapters.speaches import SpeachesServer
from vt_api.adapters.sql.database import Database
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.speech_settings import SqlSpeechSettingsRepository
from vt_api.adapters.whispercpp import WhisperCppSpeechToText
from vt_api.config import Settings
from vt_api.container import Container
from vt_api.domain.llm import (
    RegisteredProvider,
    SavedLlmSettings,
    TaskAssignment,
    environment_config,
)
from vt_api.main import create_app
from vt_api.ports.speech import ModelFiles
from vt_api.services.learner import LearnerService
from vt_api.services.llm import LlmService
from vt_api.services.speech import SpeechService
from vt_contracts.llm import ENVIRONMENT_PROVIDER_ID, LlmTask
from vt_contracts.speech import SpeechSettings, SttEngine
from vt_contracts.ws import (
    SERVER_EVENT,
    AssistantTextDone,
    Correction,
    ErrorEvent,
    ServerEvent,
    SessionReady,
    TurnMetrics,
)

VOICE = b"\x01\x00" * 2_400  # 0.1 s of PCM16 at 24 kHz
HALF_A_SECOND = bytes(16_000)  # PCM16 at 16 kHz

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


def _sse(*texts: str) -> httpx2.Response:
    chunks = [
        {
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}],
        }
        for text in texts
    ]
    body = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"
    return httpx2.Response(200, text=body, headers={"content-type": "text/event-stream"})


def _provider(request: httpx2.Request) -> httpx2.Response:
    if request.url.path.endswith("/audio/transcriptions"):
        return httpx2.Response(200, json={"text": "I have went to the beach"})
    if request.url.path.endswith("/audio/speech"):
        return httpx2.Response(200, content=VOICE, headers={"content-type": "audio/pcm"})
    if request.url.path.endswith("/models"):
        model = {"id": "whisper", "object": "model", "created": 0, "owned_by": "speaches"}
        return httpx2.Response(200, json={"object": "list", "data": [model]})
    system = json.loads(request.content)["messages"][0]["content"]
    if "corrections as JSON" in system:
        return _sse(json.dumps(CORRECTION))
    return _sse("Nice", "! What did you do?")


def _refused(request: httpx2.Request) -> httpx2.Response:
    """The whisper.cpp server's port, with nothing listening on it."""
    raise httpx2.ConnectError("Connection refused", request=request)


type Handler = (
    Callable[[httpx2.Request], httpx2.Response]
    | Callable[[httpx2.Request], Coroutine[None, None, httpx2.Response]]
)
"""What `httpx2.MockTransport` takes: a plain or an async function."""


def _client(
    database: Database,
    learner_service: LearnerService,
    *,
    stt_engine: SttEngine = "openai",
    files: ModelFiles | None = None,
    handler: Handler = _provider,
) -> TestClient:
    """The real app. Every provider (chat, speech) answers through `handler`; the
    environment's chat provider is `http://llm/v1` with model "m" and no key."""
    transport = httpx2.MockTransport(handler)
    chat_models = SdkChatModelFactory(
        openai_http=httpx2.AsyncClient(transport=transport),
        anthropic_http=httpx2.AsyncClient(transport=transport),
        max_retries=0,
    )
    environment = environment_config(
        kind="openai_compatible", base_url="http://llm/v1", model="m", api_key=SecretStr("")
    )
    llm = LlmService(
        repository=SqlLlmConfigRepository(database),
        chat_models=chat_models,
        environment=environment,
    )

    def speech_client(base_url: str) -> openai.AsyncOpenAI:
        return openai.AsyncOpenAI(
            api_key="none",
            base_url=base_url,
            http_client=httpx2.AsyncClient(transport=transport),
            max_retries=0,
        )

    stt = OpenAISpeechToText(speech_client("http://stt/v1"))
    tts = OpenAITextToSpeech(speech_client("http://tts/v1"))
    speech = SpeechService(
        repository=SqlSpeechSettingsRepository(database),
        stt=stt,
        tts=tts,
        recognition_server=create_autospec(SpeachesServer, instance=True),
        voice_server=create_autospec(SpeachesServer, instance=True),
        files=files,
        defaults=SpeechSettings(
            stt_model="whisper",
            stt_engine=stt_engine,
            stt_gpu_model="ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
            tts_model="kokoro",
            tts_voice="af_heart",
            tts_speed=1.0,
            max_turn_s=120,
        ),
        gpu_stt=WhisperCppSpeechToText(
            httpx2.AsyncClient(transport=httpx2.MockTransport(_refused)),
            "http://stt-gpu:8080/v1",
            "/models",
        ),
    )
    container = Container(
        llm=llm,
        learner=learner_service,
        speech=speech,
    )
    return TestClient(create_app(Settings(_env_file=None), container=container))


@pytest.fixture
def client(database: Database, learner_service: LearnerService) -> TestClient:
    return _client(database, learner_service)


def _speak(ws: WebSocketTestSession, pcm: bytes = HALF_A_SECOND) -> None:
    for start in range(0, len(pcm), 640):  # 20 ms frames
        ws.send_bytes(pcm[start : start + 640])
    ws.send_text(json.dumps({"type": "input.commit", "v": 1}))


def _receive(ws: WebSocketTestSession, count: int) -> list[ServerEvent]:
    return [SERVER_EVENT.validate_json(ws.receive_text()) for _ in range(count)]


def _receive_until(ws: WebSocketTestSession, kind: str) -> list[ServerEvent | bytes]:
    """Events and audio frames, up to and including the first event of type `kind`."""
    frames: list[ServerEvent | bytes] = []
    while True:
        message = ws.receive()
        if (pcm := message.get("bytes")) is not None:
            frames.append(pcm)
            continue
        event = SERVER_EVENT.validate_json(message["text"])
        frames.append(event)
        if event.type == kind:
            return frames


def test_a_conversation_over_the_socket(client: TestClient) -> None:
    with client.websocket_connect("/ws/session", headers={"origin": "tauri://localhost"}) as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        [ready] = _receive(ws, 1)
        ws.send_text(json.dumps({"type": "input.text", "v": 1, "text": "I have went to the beach"}))
        # transcript, 2 deltas, done, metrics, correction: order between the last ones varies.
        events = _receive(ws, 6)
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))

    assert ready.type == "session.ready"
    kinds = [event.type for event in events]
    assert kinds[0] == "transcript.final"
    assert sorted(kinds[1:]) == sorted(
        ["assistant.text.delta"] * 2 + ["assistant.text.done", "turn.metrics", "correction"]
    )
    correction = next(event for event in events if event.type == "correction")
    assert correction.model_dump()["corrected"] == "I went to the beach"


def test_a_spoken_turn(client: TestClient) -> None:
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        _receive(ws, 1)
        _speak(ws)
        [transcript] = _receive(ws, 1)
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))

    assert transcript.model_dump() | {"stt_ms": 0} == {
        "v": 1,
        "type": "transcript.final",
        "turn_id": "t1",
        "text": "I have went to the beach",
        "source": "voice",
        "stt_ms": 0,
        "cut": False,
    }


def test_a_session_on_a_stopped_gpu_engine_warns_and_uses_speaches(
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> None:
    """Review Focus 2: whisper.cpp is the chosen engine (`VT_STT_BACKEND`), but nothing answers
    on its port."""
    files = HfModelFiles(tmp_path / "models")
    client = _client(database, learner_service, stt_engine="whispercpp", files=files)
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        ready, warning = _receive(ws, 2)
        _speak(ws)
        [transcript] = _receive(ws, 1)
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))

    assert ready.type == "session.ready"
    assert warning.model_dump() == {
        "v": 1,
        "type": "error",
        "code": "speech_engine_unavailable",
        "message": (
            "whisper.cpp (GPU) is not running: Speaches transcribes this conversation. Start it "
            "with `just voice gpu`, or choose Speaches in Settings → Voice."
        ),
        "retryable": True,
    }
    assert transcript.model_dump()["text"] == "I have went to the beach"  # Speaches answered


def test_the_tutor_speaks(client: TestClient) -> None:
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1, "speak": True}))
        _receive(ws, 1)
        ws.send_text(json.dumps({"type": "input.text", "v": 1, "text": "Hello"}))
        frames = _receive_until(ws, "turn.metrics")
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))

    kinds = [frame if isinstance(frame, bytes) else frame.type for frame in frames]
    started = kinds.index("assistant.audio.started")
    done = kinds.index("assistant.audio.done")
    voice = kinds[started + 1 : done]
    # Two sentences, "Nice!" and "What did you do?": two clips, only audio between the brackets.
    assert b"".join(frame for frame in voice if isinstance(frame, bytes)) == VOICE * 2
    assert all(isinstance(frame, bytes) or frame.startswith("assistant.text") for frame in voice)
    metrics = frames[-1]
    assert isinstance(metrics, TurnMetrics)
    assert metrics.first_audio_ms is not None


def _text_turn(ws: WebSocketTestSession, text: str) -> list[str]:
    """Send a typed turn; the raw text frames up to its `turn.metrics`, or up to `llm_failed`
    if the reply fails (so a wrong reply fails the test instead of hanging it)."""
    ws.send_text(json.dumps({"type": "input.text", "v": 1, "text": text}))
    frames: list[str] = []
    while True:
        frames.append(ws.receive_text())
        event = SERVER_EVENT.validate_json(frames[-1])
        if isinstance(event, TurnMetrics) or (
            isinstance(event, ErrorEvent) and event.code == "llm_failed"
        ):
            return frames


def test_ws_reports_corrections_failed_once(
    database: Database, learner_service: LearnerService, caplog: pytest.LogCaptureFixture
) -> None:
    """Review Focus 5 through the real adapters: Corrections is on its own registered provider,
    which answers 401 and echoes the key back, as some servers do. The conversation replies on
    every turn, the learner is told once, and no frame or log line carries the key."""
    key = "fake" * 3 + "4010"
    grader = RegisteredProvider(
        "grader", "Grader", "openai_compatible", "http://grader/v1", SecretStr(key)
    )
    saved = SavedLlmSettings(
        providers=(grader,),
        tasks={
            "conversation": TaskAssignment(ENVIRONMENT_PROVIDER_ID, "m"),
            "corrections": TaskAssignment("grader", "small"),
        },
    )
    asyncio.run(SqlLlmConfigRepository(database).save(saved))
    served: list[tuple[str, str]] = []
    """The host and model of each chat request."""
    refused = 0

    async def handler(request: httpx2.Request) -> httpx2.Response:
        nonlocal refused
        if not request.url.path.endswith("/chat/completions"):
            return _provider(request)
        served.append((request.url.host, json.loads(request.content)["model"]))
        if request.url.host == "grader":
            refused += 1
            error = {
                "message": f"Incorrect API key provided: {key}",
                "type": "invalid_request_error",
                "code": "invalid_api_key",
            }
            return httpx2.Response(401, json={"error": error})
        # A reply waits until its turn's correction was refused, and a little longer: an error
        # sent for that correction reaches the socket before the reply's events, so a second
        # `corrections_failed` cannot slip in after the last frame the test reads.
        turn = sum(host == "llm" for host, _ in served)
        for _ in range(200):
            if refused >= turn:
                break
            await asyncio.sleep(0.005)
        await asyncio.sleep(0.05)
        return _provider(request)

    client = _client(database, learner_service, handler=handler)
    caplog.set_level(logging.INFO)
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        frames = [ws.receive_text()]
        frames += _text_turn(ws, "I have went to the beach")
        first_turn = len(frames)
        frames += _text_turn(ws, "I have saw a dolphin")
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))

    events = [SERVER_EVENT.validate_json(frame) for frame in frames]
    # The Practice header names the conversation's provider and model.
    assert events[0] == SessionReady(
        level="B1", provider="OpenAI-compatible (environment)", model="m"
    )
    reported = ErrorEvent(
        code="corrections_failed",
        message=(
            "Corrections are unavailable: The provider rejected the API key (HTTP 401). Check "
            "the Corrections task in Settings → Language model."
        ),
        retryable=True,
    )
    assert [e for e in events if isinstance(e, ErrorEvent)] == [reported]
    assert reported in events[:first_turn]  # on the first refused correction
    assert [(e.turn_id, e.text) for e in events if isinstance(e, AssistantTextDone)] == [
        ("t1", "Nice! What did you do?"),
        ("t2", "Nice! What did you do?"),
    ]
    assert [e for e in events if isinstance(e, Correction)] == []
    # Each task reached its own provider with its own model, on every turn.
    assert sorted(served) == [("grader", "small")] * 2 + [("llm", "m")] * 2
    leaked = any(key in frame for frame in frames) or key in caplog.text
    assert not leaked


def _failing_grader(key: str, status: int) -> tuple[Handler, list[tuple[str, str]]]:
    """Chat requests to the host "grader" fail with `status`, and the error body repeats the key,
    as some servers do; everything else answers as `_provider`. Also returns the host and model
    of each chat request.

    A reply waits until its turn's correction was refused, and a little longer, so an error
    sent for that correction reaches the socket before the reply's last event."""
    served: list[tuple[str, str]] = []
    counts = {"replies": 0, "refused": 0}

    async def handler(request: httpx2.Request) -> httpx2.Response:
        if not request.url.path.endswith("/chat/completions"):
            return _provider(request)
        body = json.loads(request.content)
        served.append((request.url.host, body["model"]))
        correcting = "corrections as JSON" in body["messages"][0]["content"]
        if not correcting:
            counts["replies"] += 1
            turn = counts["replies"]
            for _ in range(200):
                if counts["refused"] >= turn:
                    break
                await asyncio.sleep(0.005)
            await asyncio.sleep(0.05)
        if request.url.host != "grader":
            return _provider(request)
        if correcting:
            counts["refused"] += 1
        error = {
            "message": f"Incorrect API key provided: {key}",
            "type": "invalid_request_error",
            "code": "invalid_api_key",
        }
        return httpx2.Response(status, json={"error": error})

    return handler, served


def _save_grader(database: Database, key: str, *, conversation: bool) -> None:
    """Registers "Grader" (`http://grader/v1`) with `key`, for Corrections with the model
    "small", or for the conversation too (Corrections then follow it)."""
    grader = RegisteredProvider(
        "grader", "Grader", "openai_compatible", "http://grader/v1", SecretStr(key)
    )
    tasks: dict[LlmTask, TaskAssignment] = (
        {"conversation": TaskAssignment("grader", "small")}
        if conversation
        else {
            "conversation": TaskAssignment(ENVIRONMENT_PROVIDER_ID, "m"),
            "corrections": TaskAssignment("grader", "small"),
        }
    )
    asyncio.run(
        SqlLlmConfigRepository(database).save(SavedLlmSettings(providers=(grader,), tasks=tasks))
    )


def _one_turn(client: TestClient, text: str) -> list[str]:
    """A whole session of one typed turn: its raw frames, `session.ready` first."""
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        frames = [ws.receive_text()]
        frames += _text_turn(ws, text)
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))
    return frames


def _error_codes(frames: list[str]) -> list[str]:
    events = [SERVER_EVENT.validate_json(frame) for frame in frames]
    return [event.code for event in events if isinstance(event, ErrorEvent)]


@pytest.mark.parametrize("status", [400, 422, 500, 503])
@pytest.mark.parametrize(
    ("conversation", "reported"),
    [
        pytest.param(False, "corrections_failed", id="corrections"),
        pytest.param(True, "llm_failed", id="conversation"),
    ],
)
def test_ws_no_key_when_the_provider_repeats_it_in_an_error(
    database: Database,
    learner_service: LearnerService,
    caplog: pytest.LogCaptureFixture,
    status: int,
    conversation: bool,
    reported: str,
) -> None:
    """The provider answers a 4xx (not 401/403/404/429) or a 5xx whose body repeats the key.
    The adapters keep that body as the error's detail (`bad_request`, `unavailable`), and the
    session sends the detail on: no frame and no log line may carry the key, neither
    `corrections_failed` nor the conversation's `llm_failed`."""
    key = "fake" * 3 + "echo"
    _save_grader(database, key, conversation=conversation)
    handler, served = _failing_grader(key, status)
    client = _client(database, learner_service, handler=handler)
    caplog.set_level(logging.INFO)

    frames = _one_turn(client, "I have went to the beach")

    assert _error_codes(frames) == [reported]
    assert ("grader", "small") in served
    # Where the key leaked, without printing it.
    leaks = [f"frame {n}" for n, frame in enumerate(frames) if key in frame] + [
        f"log {record.name}" for record in caplog.records if key in caplog.handler.format(record)
    ]
    assert leaks == []


def test_ws_a_reconnect_reports_corrections_failed_again(
    database: Database, learner_service: LearnerService
) -> None:
    """The once-per-session flag lives with the socket: the app reconnects with a new one, so
    a failure that goes on is reported again, once per connection."""
    _save_grader(database, "fake" * 3 + "4011", conversation=False)
    handler, served = _failing_grader("fake" * 3 + "4011", 401)
    client = _client(database, learner_service, handler=handler)

    first = _one_turn(client, "I have went to the beach")
    second = _one_turn(client, "I have saw a dolphin")

    assert _error_codes(first) == ["corrections_failed"]
    assert _error_codes(second) == ["corrections_failed"]
    assert sorted(served) == [("grader", "small")] * 2 + [("llm", "m")] * 2


def test_ws_settings_changed_mid_session_apply_from_the_next_one(
    database: Database, learner_service: LearnerService
) -> None:
    """While a conversation runs on the environment's provider, the learner registers "Grader
    at Home" in Settings (the name typed with stray spaces) and moves the conversation to it.
    The running conversation keeps its model; the next one starts on the new one, and its
    header names the provider as registered."""
    served: list[tuple[str, str]] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        if request.url.path.endswith("/chat/completions"):
            served.append((request.url.host, json.loads(request.content)["model"]))
        return _provider(request)

    client = _client(database, learner_service, handler=handler)
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        [first_ready] = _receive(ws, 1)
        added = client.post(
            "/v1/llm/providers",
            json={
                "name": "  Grader at Home ",
                "kind": "openai_compatible",
                "base_url": "http://grader/v1",
                "api_key": "fake" * 3 + "home",
            },
        )
        assert added.status_code == 200, added.text
        [grader] = [p for p in added.json()["providers"] if not p["from_environment"]]
        moved = client.put(
            "/v1/llm/tasks/conversation", json={"provider_id": grader["id"], "model": "big"}
        )
        assert moved.status_code == 200, moved.text
        _text_turn(ws, "I have went to the beach")
        ws.send_text(json.dumps({"type": "session.end", "v": 1}))
    during = set(served)
    served.clear()

    second = _one_turn(client, "I have saw a dolphin")

    assert first_ready == SessionReady(
        level="B1", provider="OpenAI-compatible (environment)", model="m"
    )
    assert during == {("llm", "m")}
    assert SERVER_EVENT.validate_json(second[0]) == SessionReady(
        level="B1", provider="Grader at Home", model="big"
    )
    assert set(served) == {("grader", "big")}


def test_invalid_events_get_an_error_and_the_session_goes_on(client: TestClient) -> None:
    with client.websocket_connect("/ws/session") as ws:
        ws.send_text('{"type": "dance", "v": 1}')
        [error] = _receive(ws, 1)
        ws.send_text(json.dumps({"type": "input.text", "v": 1, "text": "Hi"}))
        [not_started] = _receive(ws, 1)

    assert error.model_dump()["code"] == "bad_event"
    assert not_started.model_dump()["code"] == "not_started"


@pytest.mark.parametrize("origin", ["https://evil.example", "http://localhost:9999"])
def test_other_websites_cannot_connect(client: TestClient, origin: str) -> None:
    with (
        pytest.raises(WebSocketDisconnect) as closed,
        client.websocket_connect("/ws/session", headers={"origin": origin}) as ws,
    ):
        ws.receive_text()

    assert closed.value.code == 1008


def test_the_page_the_api_serves_may_connect(client: TestClient) -> None:
    # The test client's Host header is "testserver".
    with client.websocket_connect("/ws/session", headers={"origin": "http://testserver"}) as ws:
        ws.send_text(json.dumps({"type": "session.start", "v": 1}))
        [ready] = _receive(ws, 1)

    assert ready.type == "session.ready"


def test_the_schema_describes_the_socket_events(client: TestClient) -> None:
    schema = client.get("/openapi.json").json()

    events = schema["components"]["schemas"]
    assert set(events["ClientEvent"]["discriminator"]["mapping"]) == {
        "session.start",
        "session.update",
        "input.text",
        "input.commit",
        "input.interrupt",
        "session.end",
    }
    assert "correction" in events["ServerEvent"]["discriminator"]["mapping"]
    assert client.get("/openapi.json").json() == schema  # built once, then cached


def test_speech_status(client: TestClient) -> None:
    status = client.get("/v1/speech/status").json()

    assert status["recognition_engine"] == "openai"
    assert status["recognition"] == {
        "base_url": "http://stt/v1",
        "model": "whisper",
        "reachable": True,
        "model_ready": True,
        "detail": None,
    }
    # The fake server lists only "whisper".
    assert status["synthesis"] == {
        "base_url": "http://tts/v1",
        "model": "kokoro",
        "reachable": True,
        "model_ready": False,
        "detail": "The model kokoro is not downloaded.",
    }
