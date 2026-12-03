"""`/ws/session` end to end: real session, service and adapters; the providers are faked at the
HTTP transport (OpenAI-compatible servers answering with SSE streams, JSON and raw PCM).
Conversations are saved in a temp learning folder (`VT_NOTES_DIR`) by the real notebook; its
note-taker runs only where a test starts it."""

import asyncio
import itertools
import json
import logging
import threading
import time
from collections.abc import Callable, Coroutine
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path, PurePosixPath
from typing import Any
from unittest.mock import create_autospec

import httpx2
import openai
import pytest
from fastapi.testclient import TestClient
from pydantic import SecretStr
from starlette.testclient import WebSocketTestSession
from starlette.websockets import WebSocketDisconnect

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.adapters.model_files import HfModelFiles
from vt_api.adapters.openai_stt import OpenAISpeechToText
from vt_api.adapters.openai_tts import OpenAITextToSpeech
from vt_api.adapters.speaches import SpeachesServer
from vt_api.adapters.sql.database import Database
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.notebook_settings import SqlNotebookSettingsRepository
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
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.main import create_app
from vt_api.ports.notebook import FileText
from vt_api.ports.speech import ModelFiles
from vt_api.realtime import session as realtime_session
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.services.speech import SpeechService
from vt_api.teacher import prompts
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


NOTES_PROMPT = prompts.NOTES.template.split(" for an English learner")[0]
"""How the Notes pass's system prompt starts ("You take notes")."""
NOTES_ANSWER = {
    "title": "A day at the beach",
    "summary": "Habló de un día en la playa y practicó el pasado simple.",
    "topic": "Beach day",
    "mistakes": [
        {
            "key": "past-simple-irregular",
            "label": "Pasado simple irregular",
            "examples": ["I have went → I went"],
        }
    ],
    "vocabulary": [],
    "progress": {},
    "verdicts": [],
    "requests": [],
}
"""What the Notes model answers for any conversation."""

TIMEOUT_S = 10.0
"""Long enough never to fire on a working api; a broken one fails instead of hanging."""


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
    if system.startswith(NOTES_PROMPT):
        return _sse(json.dumps(NOTES_ANSWER, ensure_ascii=False))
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


class WatchedWorker(NotebookWorker):
    """The real note-taker; `notes_queued` is set when a conversation's note is handed to it
    (the conversation's close saved it), from whichever thread runs the api."""

    def __init__(self, **kwargs: Any) -> None:
        super().__init__(**kwargs)
        self.notes_queued = threading.Event()

    def enqueue_notes(self, root: Path, path: PurePosixPath) -> None:
        super().enqueue_notes(root, path)
        self.notes_queued.set()


class WatchedGate(ProviderGate):
    """The real gate; `held_back` is set once the note-taker waits for an open conversation to
    release its provider, from whichever thread runs the api."""

    def __init__(self) -> None:
        super().__init__()
        self.held_back = threading.Event()

    async def wait_free(self, provider_id: str) -> None:
        if self.busy(provider_id):
            self.held_back.set()
        await super().wait_free(provider_id)


@dataclass(frozen=True, slots=True)
class Wiring:
    container: Container
    notebook: NotebookService
    worker: WatchedWorker
    gate: WatchedGate
    notes_dir: Path
    """`VT_NOTES_DIR`: where conversations are saved."""

    async def drain(self) -> None:
        """Wait until the note-taker has done everything queued, and what that queued."""
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()


def _notebook(
    database: Database, llm: LlmService, learner: LearnerService, notes_dir: Path
) -> tuple[NotebookService, WatchedWorker, WatchedGate]:
    """As `build_container` wires them: the worker built first, with a closure over the service
    for Automatic material; one gate, one `state.json` lock and one read cache for both."""
    gate = WatchedGate()
    state_lock = asyncio.Lock()
    cache = FolderCache()
    ids = itertools.count(1)

    async def auto_material() -> bool:
        return await notebook.auto_material()

    worker = WatchedWorker(
        llm=llm,
        learner=learner,
        folders=LocalFolderStore,
        gate=gate,
        auto_material=auto_material,
        now=lambda: datetime.now().astimezone(),
        new_id=lambda: f"w{next(ids)}",
        state_lock=state_lock,
        cache=cache,
    )
    notebook = NotebookService(
        repository=SqlNotebookSettingsRepository(database),
        folders=LocalFolderStore,
        default_folder=notes_dir,
        worker=worker,
        gate=gate,
        state_lock=state_lock,
        cache=cache,
    )
    return notebook, worker, gate


def _client(
    database: Database,
    learner_service: LearnerService,
    notes_dir: Path,
    *,
    stt_engine: SttEngine = "openai",
    files: ModelFiles | None = None,
    handler: Handler = _provider,
) -> TestClient:
    """The real app (see `_wiring`)."""
    wiring = _wiring(
        database, learner_service, notes_dir, stt_engine=stt_engine, files=files, handler=handler
    )
    return TestClient(create_app(Settings(_env_file=None), container=wiring.container))


def _wiring(
    database: Database,
    learner_service: LearnerService,
    notes_dir: Path,
    *,
    stt_engine: SttEngine = "openai",
    files: ModelFiles | None = None,
    handler: Handler = _provider,
) -> Wiring:
    """The real services. Every provider (chat, speech) answers through `handler`; the
    environment's chat provider is `http://llm/v1` with model "m" and no key. Conversations
    are saved in `notes_dir`; the note-taker is not running until `notebook.start()`."""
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
    notebook, worker, gate = _notebook(database, llm, learner_service, notes_dir)
    container = Container(
        llm=llm,
        learner=learner_service,
        speech=speech,
        notebook=notebook,
        library=LibraryService(notebook=notebook, worker=worker, cache=notebook.cache),
    )
    return Wiring(container, notebook, worker, gate, notes_dir)


@pytest.fixture
def client(database: Database, learner_service: LearnerService, tmp_path: Path) -> TestClient:
    return _client(database, learner_service, tmp_path / "notes")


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
    client = _client(
        database, learner_service, tmp_path / "notes", stt_engine="whispercpp", files=files
    )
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


def test_ws_conversation_writes_a_note(
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> None:
    """Spec "The pipeline": two typed turns, then the socket goes away (no `session.end`). The
    conversation's note is saved in `VT_NOTES_DIR` with both turns and handed to the real
    note-taker, which works on the conversation's own provider (so only once it closed) and
    completes the note."""
    wiring = _wiring(database, learner_service, tmp_path / "notes")
    app = create_app(Settings(_env_file=None), container=wiring.container)
    with TestClient(app) as client:
        portal = client.portal
        assert portal is not None  # one event loop for the api and the note-taker
        portal.call(wiring.notebook.start)
        try:
            with client.websocket_connect("/ws/session") as ws:
                ws.send_text(json.dumps({"type": "session.start", "v": 1}))
                [ready] = _receive(ws, 1)
                _text_turn(ws, "I have went to the beach")
                _text_turn(ws, "I have saw a dolphin")
            assert wiring.worker.notes_queued.wait(TIMEOUT_S), "the note was never queued"
            portal.call(wiring.drain)
            status = client.get("/v1/notebook").json()
        finally:
            portal.call(wiring.notebook.aclose)

    assert ready.type == "session.ready"
    [note] = sorted((wiring.notes_dir / "sessions").glob("*.md"))
    meta, body = split_front_matter(note.read_text(encoding="utf-8"))
    assert meta["notes"] == "done"
    assert (meta["type"], meta["level"]) == ("session", "B1")
    assert meta["conversation_model"] == "OpenAI-compatible (environment) · m"
    assert meta["title"] == NOTES_ANSWER["title"]
    mistakes = meta["mistakes"]
    assert isinstance(mistakes, list)
    assert [mistake["key"] for mistake in mistakes] == ["past-simple-irregular"]
    assert "**You:** I have went to the beach" in body
    assert "**You:** I have saw a dolphin" in body
    assert body.index("I have went to the beach") < body.index("I have saw a dolphin")
    assert body.count("**Tutor:** Nice! What did you do?") == 2
    assert (status["folder"], status["pending_notes"], status["last_error"]) == (
        str(wiring.notes_dir),
        0,
        None,
    )


def _end(ws: WebSocketTestSession) -> None:
    """`session.end`, then wait for the api to close the socket: by then the conversation is
    closed (note saved and queued, provider released)."""
    ws.send_text(json.dumps({"type": "session.end", "v": 1}))
    with pytest.raises(WebSocketDisconnect) as closed:
        ws.receive_text()
    assert closed.value.code == 1000


def _notes(notes_dir: Path) -> list[dict[str, object]]:
    """The front matter of every session note, oldest first."""
    return [
        split_front_matter(note.read_text(encoding="utf-8"))[0]
        for note in sorted((notes_dir / "sessions").glob("*.md"))
    ]


def test_session_end_saves_the_note_before_the_socket_closes(
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> None:
    """Review Focus 1 over the socket: the client sends `session.end` and waits. The api writes
    the conversation's note (turn, reply and correction) and only then closes the socket, with
    1000; the route's second `close()` writes nothing more."""
    wiring = _wiring(database, learner_service, tmp_path / "notes")
    app = create_app(Settings(_env_file=None), container=wiring.container)
    with TestClient(app) as client:
        with client.websocket_connect("/ws/session") as ws:
            ws.send_text(json.dumps({"type": "session.start", "v": 1}))
            _receive(ws, 1)
            frames = _text_turn(ws, "I have went to the beach")
            if not any('"correction"' in frame for frame in frames):
                frames.append(ws.receive_text())  # the correction, if still on its way
            _end(ws)
            on_disk = sorted((wiring.notes_dir / "sessions").glob("*.md"))
        status = client.get("/v1/notebook").json()

    [note] = on_disk  # there when the socket closed
    meta, body = split_front_matter(note.read_text(encoding="utf-8"))
    assert (meta["notes"], meta["notes_attempts"]) == ("pending", 0)  # the note-taker is off
    assert "**You:** I have went to the beach" in body
    assert "**Tutor:** Nice! What did you do?" in body
    assert "I went to the beach" in body  # the correction
    assert sorted((wiring.notes_dir / "sessions").glob("*.md")) == on_disk
    assert status["pending_notes"] == 1


def test_two_conversations_on_one_provider_keep_the_note_taker_off_it_until_both_close(
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> None:
    """Spec "It gives way to conversations": two windows, two conversations on the same
    provider. The first one ends: its note is saved at once, but the note-taker makes no call
    to the provider while the second is still open. Once the second ends, both notes are
    taken."""
    notes_calls: list[str] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        if request.url.path.endswith("/chat/completions"):
            system = json.loads(request.content)["messages"][0]["content"]
            if system.startswith(NOTES_PROMPT):
                notes_calls.append(request.url.host)
        return _provider(request)

    wiring = _wiring(database, learner_service, tmp_path / "notes", handler=handler)
    app = create_app(Settings(_env_file=None), container=wiring.container)
    with TestClient(app) as client:
        portal = client.portal
        assert portal is not None  # one event loop for both sockets and the note-taker
        portal.call(wiring.notebook.start)
        try:
            with (
                client.websocket_connect("/ws/session") as first,
                client.websocket_connect("/ws/session") as second,
            ):
                for ws in (first, second):
                    ws.send_text(json.dumps({"type": "session.start", "v": 1}))
                    _receive(ws, 1)
                _text_turn(first, "I have went to the beach")
                _text_turn(second, "I have saw a dolphin")

                _end(first)
                assert wiring.gate.held_back.wait(TIMEOUT_S), "the note-taker never waited"
                held = _notes(wiring.notes_dir)
                calls_while_open = list(notes_calls)
                busy = wiring.gate.busy(ENVIRONMENT_PROVIDER_ID)
                _end(second)
            portal.call(wiring.drain)
            status = client.get("/v1/notebook").json()
        finally:
            portal.call(wiring.notebook.aclose)

    assert [meta["notes"] for meta in held] == ["pending"]  # saved, waiting for the provider
    assert busy
    assert calls_while_open == []
    assert [meta["notes"] for meta in _notes(wiring.notes_dir)] == ["done", "done"]
    assert notes_calls == ["llm", "llm"]
    assert not wiring.gate.busy(ENVIRONMENT_PROVIDER_ID)
    assert (status["pending_notes"], status["last_error"]) == (0, None)


def test_a_hung_learning_folder_does_not_hold_up_session_ready(
    database: Database,
    learner_service: LearnerService,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Ledger (Task 8): the memory read at the start is bounded by `MEMORY_TIMEOUT_S`, through
    the real folder adapter, whose reads run in worker threads: a drive that stops answering
    (a network share gone to sleep) does not keep `session.ready` from coming, and the
    conversation goes on without memory."""
    monkeypatch.setattr(realtime_session, "MEMORY_TIMEOUT_S", 0.2)
    drive_wakes = threading.Event()
    read = LocalFolderStore._read

    def hung_read(store: LocalFolderStore, path: PurePosixPath) -> FileText | None:
        drive_wakes.wait(TIMEOUT_S)
        return read(store, path)

    monkeypatch.setattr(LocalFolderStore, "_read", hung_read)
    wiring = _wiring(database, learner_service, tmp_path / "notes")
    app = create_app(Settings(_env_file=None), container=wiring.container)
    try:
        with TestClient(app) as client, client.websocket_connect("/ws/session") as ws:
            began = time.monotonic()
            ws.send_text(json.dumps({"type": "session.start", "v": 1}))
            [ready] = _receive(ws, 1)
            took = time.monotonic() - began
            drive_wakes.set()
            frames = _text_turn(ws, "I have went to the beach")
            _end(ws)
    finally:
        drive_wakes.set()

    assert ready.type == "session.ready"
    assert took < TIMEOUT_S / 2, f"session.ready took {took:.1f} s"
    assert SERVER_EVENT.validate_json(frames[-1]).type == "turn.metrics"
    [note] = (wiring.notes_dir / "sessions").glob("*.md")
    assert "I have went to the beach" in note.read_text(encoding="utf-8")


def test_ws_reports_corrections_failed_once(
    database: Database,
    learner_service: LearnerService,
    caplog: pytest.LogCaptureFixture,
    tmp_path: Path,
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

    client = _client(database, learner_service, tmp_path / "notes", handler=handler)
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
    tmp_path: Path,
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
    client = _client(database, learner_service, tmp_path / "notes", handler=handler)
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
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> None:
    """The once-per-session flag lives with the socket: the app reconnects with a new one, so
    a failure that goes on is reported again, once per connection."""
    _save_grader(database, "fake" * 3 + "4011", conversation=False)
    handler, served = _failing_grader("fake" * 3 + "4011", 401)
    client = _client(database, learner_service, tmp_path / "notes", handler=handler)

    first = _one_turn(client, "I have went to the beach")
    second = _one_turn(client, "I have saw a dolphin")

    assert _error_codes(first) == ["corrections_failed"]
    assert _error_codes(second) == ["corrections_failed"]
    assert sorted(served) == [("grader", "small")] * 2 + [("llm", "m")] * 2


def test_ws_settings_changed_mid_session_apply_from_the_next_one(
    database: Database, learner_service: LearnerService, tmp_path: Path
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

    client = _client(database, learner_service, tmp_path / "notes", handler=handler)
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
