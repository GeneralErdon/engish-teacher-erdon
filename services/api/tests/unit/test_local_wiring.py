"""Local mode's wiring (spec: "The api: local mode" → "The wiring in local mode"; plan Task 7).

- `local_engine_models`: what the engines serve, read from the models folder.
- The ensured adapters: a request that needs an engine starts it first ("the next request that
  needs it tries again"), over a real `EngineSupervisor`.
- `build_container` in local mode, through its test seam (`launcher`, `probe`): the fake launcher
  "runs" `llama-server` as an in-process HTTP server on the port of its argv, with the key of its
  environment, answering as the pinned router (b12556) does. Nothing runs a real engine here
  (`tests/engines` does). Docker's servers (`VT_STT_*`, `VT_TTS_*`, `VT_LLM_*`) point at a port
  that counts connections: local mode must never call them.
"""

import asyncio
import contextlib
import itertools
import json
import logging
import sys
from collections.abc import AsyncIterator, Awaitable, Callable, Collection, Mapping, Sequence
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import pytest
import uvicorn
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse, Response

from vt_api.adapters.model_files import HfModelFiles
from vt_api.config import Settings
from vt_api.container import build_container
from vt_api.domain.engines import (
    GIVE_UP_FAILURES,
    EngineName,
    RouterModel,
    executable,
    llama_argv,
    llama_env,
    router_preset,
    whisper_argv,
)
from vt_api.domain.llm import ChatMessage, ProviderError
from vt_api.domain.local_models import LOCAL_CHAT, LocalChatEntry
from vt_api.domain.speech import (
    DEFAULT_GPU_MODEL,
    KOKORO_ALIAS,
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_BASE_Q8,
    LOCAL_VOICE,
    VoiceChoice,
    split_model_id,
)
from vt_api.ports.llm import ChatModel
from vt_api.realtime.session import ConversationSession
from vt_api.services.engines import (
    EngineModels,
    EngineSupervisor,
    EngineUnavailable,
    EnsuredGpuSpeechToText,
    EnsuredTextToSpeech,
    local_engine_models,
)
from vt_api.services.notebook import NotebookService
from vt_contracts.llm import (
    ENVIRONMENT_PROVIDER_ID,
    ProviderCreate,
    RegisteredProviderView,
    TaskInput,
    TaskView,
)
from vt_contracts.speech import DownloadProgress, ModelStatus, VoicePreview
from vt_contracts.ws import (
    ErrorEvent,
    InputText,
    ServerEvent,
    SessionEnd,
    SessionReady,
    SessionStart,
)

REAL_TIMEOUT_S = 20.0
"""A guard against a hang only."""
WINDOWS = sys.platform == "win32"
KEY = "router" * 3 + "1357"
"""Built, not a literal: secret scanners flag key-like literals."""
NOBODY = "http://127.0.0.1:9/v1"
"""Docker's servers, where a test needs no listener: nothing may call them."""
HINT = "Try a smaller local model in Settings → Language model."

SMALL_CHAT, MEDIUM_CHAT, LARGE_CHAT = LOCAL_CHAT
KOKORO = LOCAL_VOICE.model_id
SMALL_Q8 = DEFAULT_GPU_MODEL
BASE_Q8 = LOCAL_BASE_Q8.model_id
COMMIT = "5359861c739e955e79d9a303bcbc70fb988958b1"
VOICE = VoiceChoice(KOKORO, "af_heart", 0.95)


# ---------------------------------------------------------------- the models folder


def _repo_folder(repo: str) -> str:
    return "models--" + repo.replace("/", "--")


def _models_dir(tmp_path: Path) -> Path:
    """Review Focus 1: a user name with a space and accents (`C:\\Users\\José Pérez\\…`)."""
    return tmp_path / "José Pérez" / "voice tutor" / "models"


def _file(models_dir: Path, model_id: str) -> Path:
    repo, file = split_model_id(model_id)
    assert file is not None
    return models_dir / _repo_folder(repo) / "snapshots" / COMMIT / file


class FolderFiles:
    """`ModelFiles` over complete models, at the paths of a Hugging Face cache."""

    def __init__(self, models: Collection[str]) -> None:
        self.models = set(models)

    def progress(self) -> tuple[str, DownloadProgress] | None:
        return None

    async def download(self, model_id: str) -> None:
        raise NotImplementedError

    async def cancel(self) -> None:
        raise NotImplementedError

    async def delete(self, model_id: str) -> None:
        raise NotImplementedError

    async def incomplete(self) -> set[str]:
        return set()

    async def present(self, model_ids: Collection[str]) -> set[str]:
        return {model_id for model_id in model_ids if model_id in self.models}

    async def snapshot_path(self, model_id: str) -> str | None:
        repo, file = split_model_id(model_id)
        if file is None or model_id not in self.models:
            return None
        return f"{_repo_folder(repo)}/snapshots/{COMMIT}/{file}"

    async def snapshot_dir(self, model_id: str) -> str | None:
        repo, file = split_model_id(model_id)
        if file is not None or model_id not in self.models:
            return None
        return f"{_repo_folder(repo)}/snapshots/{COMMIT}"

    def cleanup(self) -> None:
        raise NotImplementedError


def _kokoro(models_dir: Path) -> RouterModel:
    snapshot = models_dir / _repo_folder(KOKORO) / "snapshots" / COMMIT
    return RouterModel(
        KOKORO_ALIAS, snapshot / KOKORO_MODEL_FILE, mmproj=snapshot / KOKORO_MMPROJ_FILE
    )


def _chat(models_dir: Path, entry: LocalChatEntry) -> RouterModel:
    return RouterModel(entry.alias, _file(models_dir, entry.model_id))


def _chosen(model_id: str) -> Callable[[], Awaitable[str]]:
    async def chosen() -> str:
        await asyncio.sleep(0)  # the speech settings, read from the database
        return model_id

    return chosen


_BY_KEY = {"kokoro": KOKORO} | {entry.key: entry.model_id for entry in LOCAL_CHAT}


@pytest.mark.parametrize(
    ("installed", "served"),
    [
        pytest.param((), (), id="nothing"),
        pytest.param(("kokoro",), ("kokoro",), id="the-voice"),
        pytest.param(
            ("chat-large", "kokoro", "chat-small"),
            ("kokoro", "chat-small", "chat-large"),
            id="the-voice-first-then-the-tiers-in-order",
        ),
        pytest.param(("chat-medium",), ("chat-medium",), id="a-chat-model-without-the-voice"),
        pytest.param(
            ("chat-large", "chat-medium", "chat-small", "kokoro"),
            ("kokoro", "chat-small", "chat-medium", "chat-large"),
            id="everything",
        ),
    ],
)
async def test_local_engine_models(
    tmp_path: Path, installed: tuple[str, ...], served: tuple[str, ...]
) -> None:
    """The router serves Kokoro first, then each installed local chat model in `LOCAL_CHAT`
    order; recognition serves the selected whisper.cpp file. Every path is the models folder's,
    spaces and accents included, and the preset can hold them."""
    models_dir = _models_dir(tmp_path)
    files = FolderFiles([_BY_KEY[key] for key in installed] + [SMALL_Q8])

    models = await local_engine_models(
        files=files, models_dir=models_dir, recognition_model=_chosen(SMALL_Q8)
    )

    expected = {"kokoro": _kokoro(models_dir)} | {e.key: _chat(models_dir, e) for e in LOCAL_CHAT}
    assert models == EngineModels(
        router=tuple(expected[key] for key in served),
        recognition=_file(models_dir, SMALL_Q8),
    )
    preset = router_preset(models.router)
    assert all(str(model.model) in preset for model in models.router)


async def test_local_engine_models_serve_the_selected_recognition_file(tmp_path: Path) -> None:
    """The selected file, read anew each time (a new choice restarts recognition on it), and
    nothing while it is not in the folder."""
    models_dir = _models_dir(tmp_path)
    files = FolderFiles([SMALL_Q8, KOKORO])

    on_small = await local_engine_models(
        files=files, models_dir=models_dir, recognition_model=_chosen(SMALL_Q8)
    )
    on_base_missing = await local_engine_models(
        files=files, models_dir=models_dir, recognition_model=_chosen(BASE_Q8)
    )
    files.models.add(BASE_Q8)
    on_base = await local_engine_models(
        files=files, models_dir=models_dir, recognition_model=_chosen(BASE_Q8)
    )

    assert on_small.recognition == _file(models_dir, SMALL_Q8)
    assert on_base_missing.recognition is None
    assert on_base.recognition == _file(models_dir, BASE_Q8)
    assert on_small.router == on_base_missing.router == on_base.router == (_kokoro(models_dir),)


# ---------------------------------------------------------------- fake engines


@dataclass
class RouterState:
    """What the fake router serves, and what it was asked. Its answers are b12556's."""

    models: tuple[str, ...] = (KOKORO_ALIAS, MEDIUM_CHAT.alias)
    voices: tuple[str, ...] = ("af_heart", "bm_george", "jf_alpha", "zf_xiaobei")
    load_answer: tuple[int, dict[str, Any]] = (200, {"success": True})
    """b12556 says success at once, and loads in the background."""
    chat_answer: tuple[int, dict[str, Any]] | None = None
    """`None`: a reply."""
    loads: list[str] = field(default_factory=list)
    chats: list[str] = field(default_factory=list)
    speech: list[dict[str, Any]] = field(default_factory=list)
    refused: list[str] = field(default_factory=list)
    """Requests without the router's key."""


def _llama_body(status: int, message: str, kind: str = "server_error") -> dict[str, Any]:
    return {"error": {"code": status, "message": message, "type": kind}}


def _llama_error(status: int, message: str, kind: str) -> Response:
    return JSONResponse(_llama_body(status, message, kind), status_code=status)


def _sse_reply(text: str) -> str:
    chunk = {
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "m",
        "choices": [
            {"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": None}
        ],
    }
    return f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n"


@dataclass
class WhisperState:
    """What the fake whisper-server was asked."""

    loads: list[bytes] = field(default_factory=list)
    """The body of each `POST /v1/load` (multipart: the model's path in field `model`)."""
    transcriptions: int = 0


def _whisper_app(state: WhisperState) -> FastAPI:
    """`whisper-server --request-path /v1 --inference-path /audio/transcriptions`, as far as the
    recognition adapter uses it (no key: whisper-server has none)."""
    app = FastAPI()

    @app.get("/v1/health")
    async def health() -> Response:
        return JSONResponse({"status": "ok"})

    @app.post("/v1/load")  # under `--request-path`, as every route
    async def load(request: Request) -> Response:
        state.loads.append(await request.body())
        return JSONResponse({"status": "ok"})

    @app.post("/v1/audio/transcriptions")
    async def transcriptions(request: Request) -> Response:
        await request.body()
        state.transcriptions += 1
        return JSONResponse({"text": " Hello there."})

    return app


def _router_app(state: RouterState, key: str) -> FastAPI:
    """`llama-server` in router mode, as far as the api uses it."""
    app = FastAPI()

    def authorized(request: Request) -> bool:
        if request.headers.get("authorization") == f"Bearer {key}":
            return True
        state.refused.append(f"{request.method} {request.url.path}")
        return False

    def unauthorized() -> Response:
        return _llama_error(401, "Invalid API Key", "authentication_error")

    @app.get("/health")
    async def health() -> Response:
        return JSONResponse({"status": "ok"})

    @app.get("/props")
    async def props(request: Request) -> Response:
        if not authorized(request):
            return unauthorized()
        model = request.query_params.get("model", "")
        if model not in state.models:
            return _llama_error(400, f"model '{model}' not found", "invalid_request_error")
        voices = list(state.voices) if model == KOKORO_ALIAS else []
        return JSONResponse({"model_alias": model, "voices": voices})

    @app.get("/v1/models")
    async def models(request: Request) -> Response:
        if not authorized(request):
            return unauthorized()
        listed = [
            {"id": model, "object": "model", "created": 0, "owned_by": "llamacpp"}
            for model in state.models
        ]
        return JSONResponse({"object": "list", "data": listed})

    @app.post("/models/load")
    async def load(request: Request) -> Response:
        if not authorized(request):
            return unauthorized()
        state.loads.append(str((await request.json()).get("model")))
        status, answer = state.load_answer
        return JSONResponse(answer, status_code=status)

    @app.post("/v1/chat/completions")
    async def chat(request: Request) -> Response:
        if not authorized(request):
            return unauthorized()
        state.chats.append(str((await request.json()).get("model")))
        if state.chat_answer is not None:
            status, answer = state.chat_answer
            return JSONResponse(answer, status_code=status)
        return Response(_sse_reply("Hello!"), media_type="text/event-stream")

    @app.post("/v1/audio/speech")
    async def speech(request: Request) -> Response:
        if not authorized(request):
            return unauthorized()
        state.speech.append(await request.json())
        return Response(b"\x01\x00" * 240, media_type="audio/pcm")

    return app


async def _serve(app: FastAPI, port: int) -> tuple[uvicorn.Server, asyncio.Task[None]]:
    """`app` on `127.0.0.1:port`, listening when this returns."""
    server = uvicorn.Server(
        uvicorn.Config(app, host="127.0.0.1", port=port, log_config=None, lifespan="off", ws="none")
    )
    serving = asyncio.create_task(server.serve())
    async with asyncio.timeout(REAL_TIMEOUT_S):
        while not server.started:
            if serving.done():
                serving.result()
                raise OSError(f"the fake router did not listen on port {port}")
            await asyncio.sleep(0.01)
    return server, serving


@dataclass(frozen=True)
class Started:
    """One call to `ProcessLauncher.start`."""

    engine: str
    argv: list[str]
    env: dict[str, str] | None
    log_file: Path
    cwd: Path | None = None
    """Its working folder; `None`: the api's."""


class FakeProcess:
    """An engine that runs until it is stopped. The router's serves HTTP meanwhile."""

    def __init__(
        self,
        pid: int,
        server: uvicorn.Server | None = None,
        serving: asyncio.Task[None] | None = None,
    ) -> None:
        self.pid = pid
        self.code: int | None = None
        self._server = server
        self._serving = serving
        self._ended = asyncio.Event()

    @property
    def alive(self) -> bool:
        return self.code is None

    async def wait(self) -> int:
        await self._ended.wait()
        if self._serving is not None:
            await asyncio.wait({self._serving})  # its port is free once it has exited
        assert self.code is not None
        return self.code

    def terminate(self) -> None:
        self._end(-15)

    def kill(self) -> None:
        if self._server is not None:
            self._server.force_exit = True
        self._end(-9)

    def _end(self, code: int) -> None:
        if self.code is None:
            self.code = code
            if self._server is not None:
                self._server.should_exit = True
            self._ended.set()


def _port(argv: Sequence[str]) -> int:
    return int(argv[list(argv).index("--port") + 1])


class FakeLauncher:
    """Records each launch in `started` (and `launch <engine>` in `events`). With `router`
    set, `llama-server` serves it on its argv's port, with its environment's key."""

    def __init__(self, events: list[str] | None = None) -> None:
        self.events = events if events is not None else []
        self.started: list[Started] = []
        self.processes: list[FakeProcess] = []
        self.error: OSError | None = None
        """Raised by every launch: the binary cannot start."""
        self.router: RouterState | None = None
        self.whisper: WhisperState | None = None
        """When set, `whisper-server` serves it on its argv's port."""
        self._pids = itertools.count(4_100)

    async def start(
        self,
        argv: Sequence[str],
        *,
        log_file: Path,
        env: Mapping[str, str] | None = None,
        cwd: Path | None = None,
    ) -> FakeProcess:
        await asyncio.sleep(0)  # a real start awaits the OS
        engine = "router" if Path(argv[0]).name.startswith("llama-server") else "recognition"
        self.started.append(
            Started(engine, list(argv), None if env is None else dict(env), log_file, cwd)
        )
        self.events.append(f"launch {engine}")
        if self.error is not None:
            raise OSError(self.error.errno, self.error.strerror)
        server: uvicorn.Server | None = None
        serving: asyncio.Task[None] | None = None
        if engine == "router" and self.router is not None:
            key = (env or {}).get("LLAMA_API_KEY", "")
            server, serving = await _serve(_router_app(self.router, key), _port(argv))
        if engine == "recognition" and self.whisper is not None:
            server, serving = await _serve(_whisper_app(self.whisper), _port(argv))
        process = FakeProcess(next(self._pids), server, serving)
        self.processes.append(process)
        return process


class FakeProbe:
    """Healthy while `up`: the fake router listens before its launch returns."""

    def __init__(self) -> None:
        self.up = True
        self.asked: list[tuple[str, str | None]] = []

    async def healthy(self, url: str, api_key: str | None = None) -> bool:
        await asyncio.sleep(0)  # a real probe awaits the network
        self.asked.append((url, api_key))
        return self.up


# ---------------------------------------------------------------- the ensured adapters


class InnerStt:
    """whisper.cpp's adapter: records each call in `events`."""

    def __init__(self, events: list[str]) -> None:
        self.events = events

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        self.events.append(f"transcribe {model}")
        return "hello"

    async def status(self, model: str) -> ModelStatus:
        self.events.append(f"status {model}")
        return ModelStatus(
            base_url="http://127.0.0.1:47002/v1", model=model, reachable=True, model_ready=True
        )

    async def running(self) -> bool:
        self.events.append("running")
        return True

    async def load(self, model: str) -> None:
        self.events.append(f"load {model}")


class InnerTts:
    """The router's voice adapter: records each call in `events`."""

    def __init__(self, events: list[str]) -> None:
        self.events = events

    async def synthesize(self, text: str, voice: VoiceChoice) -> AsyncIterator[bytes]:
        self.events.append(f"synthesize {text}")
        yield b"\x01\x00"

    async def status(self, model: str) -> ModelStatus:
        self.events.append(f"status {model}")
        return ModelStatus(
            base_url="http://127.0.0.1:47001/v1", model=model, reachable=True, model_ready=True
        )


async def _no_wait(_seconds: float) -> None:
    await asyncio.sleep(0)


def _supervisor(
    tmp_path: Path,
    launcher: FakeLauncher,
    probe: FakeProbe,
    models: EngineModels,
    sleep: Callable[[float], Awaitable[None]] = _no_wait,
) -> EngineSupervisor:
    async def current() -> EngineModels:
        return models

    ports = itertools.count(47_001)
    return EngineSupervisor(
        engines_dir=tmp_path / "engines",
        run_dir=tmp_path / "run",
        log_dir=tmp_path / "logs",
        models=current,
        launcher=launcher,
        probe=probe,
        port=lambda: next(ports),
        new_key=lambda: KEY,
        sleep=sleep,
    )


async def _spoken(chunks: AsyncIterator[bytes]) -> bytes:
    return b"".join([chunk async for chunk in chunks])


async def _turns(count: int = 200) -> None:
    for _ in range(count):
        await asyncio.sleep(0)


async def test_ensured_adapters_start_the_engine_first(tmp_path: Path) -> None:
    """A request that needs an engine waits until it runs: recognition before loading or
    transcribing, the router before speaking. Nothing reaches an engine that is not up."""
    events: list[str] = []
    launcher, probe = FakeLauncher(events), FakeProbe()
    probe.up = False  # both engines are still starting
    small = tmp_path / "ggml-small.en-q8_0.bin"
    supervisor = _supervisor(tmp_path, launcher, probe, EngineModels(router=(), recognition=small))
    stt = EnsuredGpuSpeechToText(InnerStt(events), supervisor)
    tts = EnsuredTextToSpeech(InnerTts(events), supervisor)
    try:
        await supervisor.start()
        loading = asyncio.create_task(stt.load("small.bin"))
        speaking = asyncio.create_task(_spoken(tts.synthesize("Hi", VOICE)))
        await _turns()

        assert not loading.done()
        assert not speaking.done()
        assert "load small.bin" not in events
        assert "synthesize Hi" not in events

        probe.up = True
        async with asyncio.timeout(REAL_TIMEOUT_S):
            await loading
            assert await speaking == b"\x01\x00"
            assert await stt.transcribe(b"RIFF", "small.bin", 30.0) == "hello"
            assert await stt.running() is True
            assert (await stt.status("small.bin")).model_ready is True
            assert (await tts.status(KOKORO)).model_ready is True

        assert events.index("launch recognition") < events.index("load small.bin")
        assert events.index("launch router") < events.index("synthesize Hi")
        assert "transcribe small.bin" in events
    finally:
        await supervisor.aclose()


async def test_ensured_adapters_report_an_engine_that_cannot_run(tmp_path: Path) -> None:
    """No recognition model, and a router binary that cannot start: the requests raise
    `EngineUnavailable` (a `ProviderError`) without reaching the engines, and the status and
    health questions answer instead of raising."""
    events: list[str] = []
    launcher = FakeLauncher(events)
    launcher.error = OSError(8, "Exec format error")
    supervisor = _supervisor(
        tmp_path, launcher, FakeProbe(), EngineModels(router=(), recognition=None)
    )
    stt = EnsuredGpuSpeechToText(InnerStt(events), supervisor)
    tts = EnsuredTextToSpeech(InnerTts(events), supervisor)
    try:
        await supervisor.start()
        async with asyncio.timeout(REAL_TIMEOUT_S):
            with pytest.raises(EngineUnavailable) as no_model:
                await stt.load("small.bin")
            with pytest.raises(EngineUnavailable):
                await stt.transcribe(b"RIFF", "small.bin", 30.0)
            running = await stt.running()
            recognition = await stt.status("small.bin")
            with pytest.raises(EngineUnavailable) as no_router:
                await _spoken(tts.synthesize("Hi", VOICE))
            voice = await tts.status(KOKORO)
    finally:
        await supervisor.aclose()

    assert running is False
    assert (recognition.model, recognition.reachable, recognition.model_ready) == (
        "small.bin",
        False,
        False,
    )
    assert recognition.detail == no_model.value.message
    assert "Exec format error" in no_router.value.message
    assert (voice.model, voice.reachable, voice.model_ready) == (KOKORO, False, False)
    assert voice.detail is not None
    assert "Exec format error" in voice.detail
    assert [event for event in events if not event.startswith("launch")] == []


# ---------------------------------------------------------------- build_container


@dataclass
class Calls:
    url: str = ""
    """`<root>/v1`, as an OpenAI-compatible server's base URL."""
    root: str = ""
    connections: int = 0
    received: bytearray = field(default_factory=bytearray)
    """The head of each request that reached it."""


@asynccontextmanager
async def _nobody_home() -> AsyncIterator[Calls]:
    """A port that counts connections, keeps each request's head and hangs up: Docker's servers
    for local mode, or a proxy nothing should use."""
    calls = Calls()

    async def hang_up(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        calls.connections += 1
        with contextlib.suppress(OSError, TimeoutError, asyncio.IncompleteReadError):
            async with asyncio.timeout(2.0):
                calls.received += await reader.readuntil(b"\r\n\r\n")
        writer.close()
        with contextlib.suppress(OSError):
            await writer.wait_closed()

    server = await asyncio.start_server(hang_up, "127.0.0.1", 0)
    calls.root = f"http://127.0.0.1:{server.sockets[0].getsockname()[1]}"
    calls.url = f"{calls.root}/v1"
    try:
        yield calls
    finally:
        server.close()
        await server.wait_closed()


def _data(tmp_path: Path) -> Path:
    """The app's data folder (Tauri's `app_data_dir`): `models/`, and the api's `run/` and
    `logs/` beside it."""
    return _models_dir(tmp_path).parent


def _settings(tmp_path: Path, elsewhere: str = NOBODY, **changes: Any) -> Settings:
    """Local mode as the desktop app starts the api. Docker's servers are `elsewhere`."""
    engines_dir = tmp_path / "engines"
    engines_dir.mkdir(exist_ok=True)
    models_dir = _models_dir(tmp_path)
    models_dir.mkdir(parents=True, exist_ok=True)
    values: dict[str, Any] = {
        "database_url": f"sqlite:///{tmp_path}/voice-tutor.db",
        "secret_key_file": tmp_path / "secret.key",
        "keyring": False,
        "notes_dir": tmp_path / "notes",
        "local_engines_dir": engines_dir,
        "speech_models_dir": models_dir,
        "stt_base_url": elsewhere,
        "tts_base_url": elsewhere,
        "stt_gpu_base_url": elsewhere,
        "llm_base_url": elsewhere,
        **changes,
    }
    return Settings(_env_file=None, **values)


def _router_port(base_url: str) -> int:
    port = urlsplit(base_url).port
    assert port is not None
    return port


async def _reply(model: ChatModel) -> str:
    return "".join([chunk async for chunk in model.stream([ChatMessage("user", "Hi!")])])


@pytest.mark.parametrize("own_log_dir", [False, True])
async def test_local_wiring_builds_without_speaches(tmp_path: Path, own_log_dir: bool) -> None:
    """`VT_LOCAL_ENGINES_DIR` set: the router runs as the plan says (its argv, its key in its
    environment, its log), the environment's provider is "This computer" on the router, the
    speech settings are local ones, the voices come from the router, and neither Speaches nor
    `VT_LLM_*` is ever called. No engine outlives the container."""
    launcher, probe = FakeLauncher(), FakeProbe()
    router = launcher.router = RouterState()
    data = _data(tmp_path)
    log_dir = tmp_path / "api logs" if own_log_dir else data / "logs"
    changes = {"log_dir": log_dir} if own_log_dir else {}

    async with asyncio.timeout(REAL_TIMEOUT_S), _nobody_home() as docker:
        settings = _settings(tmp_path, docker.url, **changes)
        async with build_container(settings, launcher=launcher, probe=probe) as container:
            engines = container.engines
            assert engines is not None
            await engines.ensure("router")
            router_url = engines.base_url("router")

            [started] = launcher.started  # no recognition model: whisper-server waits
            binary = executable(tmp_path / "engines", "llama", windows=WINDOWS)
            preset = data / "run" / "models.ini"
            assert started.argv == llama_argv(binary, port=_router_port(router_url), preset=preset)
            assert started.env == llama_env(engines.router_key)
            assert started.log_file == log_dir / "router.log"
            assert preset.is_file()
            states = {status.engine: status.state for status in engines.status()}
            assert states == {"router": "running", "recognition": "stopped"}

            llm = await container.llm.view()
            [provider] = llm.providers
            assert provider.model_dump(exclude={"api_key_hint"}) == {
                "id": ENVIRONMENT_PROVIDER_ID,
                "name": "This computer",
                "kind": "openai_compatible",
                "base_url": f"{router_url}/v1",
                "api_key_set": True,
                "from_environment": True,
            }
            assert llm.tasks[0] == TaskView(
                task="conversation",
                provider_id=ENVIRONMENT_PROVIDER_ID,
                model=MEDIUM_CHAT.alias,
                same_as_conversation=False,
            )
            # The installed local chat models, without the voice the router also serves.
            assert await container.llm.provider_models(ENVIRONMENT_PROVIDER_ID) == [
                MEDIUM_CHAT.alias
            ]

            speech = await container.speech.view()
            assert (speech.stt_engine, speech.stt_gpu_model, speech.tts_model) == (
                "whispercpp",
                SMALL_Q8,
                KOKORO,
            )
            assert speech.tts_voice == "af_heart"
            models = await container.speech.models()
            assert models.mode == "local"
            assert [engine.engine for engine in models.engines] == ["whispercpp"]
            voices = await container.speech.voices(KOKORO)
            assert [voice.id for voice in voices] == ["af_heart", "bm_george"]
            wav = await container.speech.preview(
                VoicePreview(model=KOKORO, voice="af_heart", speed=0.95)
            )
            assert wav.startswith(b"RIFF")
        assert launcher.processes
        assert not any(process.alive for process in launcher.processes)
    assert docker.connections == 0
    [spoken] = router.speech
    assert (spoken["model"], spoken["voice"], spoken["stream_format"]) == (
        KOKORO_ALIAS,
        "af_heart",
        "audio",
    )
    assert router.refused == []


async def _start(settings: Callable[[], Settings], launcher: FakeLauncher) -> None:
    async with build_container(settings(), launcher=launcher, probe=FakeProbe()):
        pass


async def test_local_wiring_needs_a_models_dir(tmp_path: Path) -> None:
    """Tauri always sets `VT_SPEECH_MODELS_DIR`; without it the api stops at once with a
    message that names it, before any engine starts."""
    launcher = FakeLauncher()

    with pytest.raises((ValueError, RuntimeError), match="VT_SPEECH_MODELS_DIR"):
        await _start(lambda: _settings(tmp_path, speech_models_dir=None), launcher)

    assert launcher.started == []


async def test_docker_wiring_is_unchanged(tmp_path: Path) -> None:
    """Without `VT_LOCAL_ENGINES_DIR`: no engines, Speaches asked for the speech models, and
    the environment's provider named as today."""
    async with asyncio.timeout(REAL_TIMEOUT_S), _nobody_home() as speaches:
        values: dict[str, Any] = {
            "database_url": f"sqlite:///{tmp_path}/voice-tutor.db",
            "secret_key_file": tmp_path / "secret.key",
            "keyring": False,
            "notes_dir": tmp_path / "notes",
            "stt_base_url": speaches.url,
            "tts_base_url": speaches.url,
            "stt_gpu_base_url": speaches.url,
            "llm_base_url": NOBODY,
        }
        settings = Settings(_env_file=None, **values)
        assert not settings.local
        async with build_container(settings) as container:
            engines = container.engines
            models = await container.speech.models()
            llm = await container.llm.view()
        assert speaches.connections > 0

    assert engines is None
    assert models.mode == "services"
    assert [(e.engine, e.running) for e in models.engines] == [
        ("openai", False),
        ("whispercpp", False),
    ]
    voices = {m.model_id for m in models.models if m.kind == "voice"}
    assert "speaches-ai/Kokoro-82M-v1.0-ONNX" in voices
    assert KOKORO not in voices
    assert llm.providers == [
        RegisteredProviderView(
            id=ENVIRONMENT_PROVIDER_ID,
            name="OpenAI-compatible (environment)",
            kind="openai_compatible",
            base_url=NOBODY,
            api_key_set=False,
            api_key_hint=None,
            from_environment=True,
        )
    ]
    assert llm.tasks[0].model == settings.llm_model


@pytest.fixture
def built_folders(monkeypatch: pytest.MonkeyPatch) -> list[dict[str, Any]]:
    """The keyword arguments of each `HfModelFiles` the container builds."""
    built: list[dict[str, Any]] = []
    build = HfModelFiles.__init__

    def recording(files: HfModelFiles, *args: Any, **kwargs: Any) -> None:
        built.append(kwargs)
        build(files, *args, **kwargs)

    monkeypatch.setattr(HfModelFiles, "__init__", recording)
    return built


async def test_local_wiring_isolates_the_download_worker(
    tmp_path: Path, built_folders: list[dict[str, Any]]
) -> None:
    """Final review: the all-in-one app's bundled interpreter runs the download worker isolated
    (`-I`, no `PYTHON*` variable, dead with the api): `test_model_files.py` says what that
    means."""
    async with asyncio.timeout(REAL_TIMEOUT_S):
        await _start(lambda: _settings(tmp_path), FakeLauncher())

    [folder] = built_folders
    assert folder.get("resume") is True
    assert folder.get("isolated") is True


async def test_docker_wiring_leaves_the_download_worker_as_it_was(
    tmp_path: Path, built_folders: list[dict[str, Any]]
) -> None:
    values: dict[str, Any] = {
        "database_url": f"sqlite:///{tmp_path}/voice-tutor.db",
        "secret_key_file": tmp_path / "secret.key",
        "keyring": False,
        "notes_dir": tmp_path / "notes",
        "speech_models_dir": tmp_path / "models",
        "stt_base_url": NOBODY,
        "tts_base_url": NOBODY,
        "stt_gpu_base_url": NOBODY,
        "llm_base_url": NOBODY,
    }
    settings = Settings(_env_file=None, **values)
    assert not settings.local

    async with asyncio.timeout(REAL_TIMEOUT_S), build_container(settings):
        pass

    [folder] = built_folders
    assert not folder.get("isolated", False)


TOO_BIG = (
    "model name=gemma-3-4b-it failed to load: ggml_vulkan: Device memory allocation of size "
    "2617245696 failed."
)
"""A local chat model too big for the GPU. (b12556 itself says only "failed to load": see
`test_memory_hint_for_the_routers_failed_to_load` in test_chat_adapters.py.)"""


@pytest.mark.parametrize("load", ["accepted", "refused"])
async def test_a_too_big_model_shows_the_provider_error(
    tmp_path: Path, caplog: pytest.LogCaptureFixture, load: str
) -> None:
    """Review Focus 3: the conversation still starts (the warm-up's failure, if any, is logged,
    not raised); its reply raises a `ProviderError` that says what happened and to pick a
    smaller model; the router itself stays running."""
    launcher, probe = FakeLauncher(), FakeProbe()
    router = launcher.router = RouterState(chat_answer=(500, _llama_body(500, TOO_BIG)))
    if load == "refused":
        router.load_answer = (500, _llama_body(500, TOO_BIG))

    async with asyncio.timeout(REAL_TIMEOUT_S), _nobody_home() as docker:
        settings = _settings(tmp_path, docker.url)
        async with build_container(settings, launcher=launcher, probe=probe) as container:
            engines = container.engines
            assert engines is not None
            with caplog.at_level(logging.WARNING, logger="vt_api.services.llm"):
                models = await container.llm.session_models()
            with pytest.raises(ProviderError) as failed:
                await _reply(models.conversation)
            states = {status.engine: status.state for status in engines.status()}
    assert docker.connections == 0

    assert router.loads == [MEDIUM_CHAT.alias]  # the warm-up asked for the conversation's model
    assert router.chats[0] == MEDIUM_CHAT.alias
    assert router.refused == []
    assert "memory" in failed.value.message
    assert failed.value.message.endswith(HINT)
    assert states["router"] == "running"
    warned = [
        record
        for record in caplog.records
        if record.name == "vt_api.services.llm" and record.levelno >= logging.WARNING
    ]
    assert len(warned) == (1 if load == "refused" else 0)


async def test_engines_stop_after_the_notebook(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """On exit the open conversation's note is written first (anti-goal: a note lost on exit),
    and the note-taker may still call the local chat model: the engines stop after it, and
    none outlives the api."""
    order: list[str] = []
    close_notebook, close_engines = NotebookService.aclose, EngineSupervisor.aclose

    async def notebook_closes(self: NotebookService) -> None:
        await close_notebook(self)
        order.append("notebook closed")

    async def engines_close(self: EngineSupervisor) -> None:
        order.append("engines closing")
        await close_engines(self)

    monkeypatch.setattr(NotebookService, "aclose", notebook_closes)
    monkeypatch.setattr(EngineSupervisor, "aclose", engines_close)
    launcher = FakeLauncher()
    launcher.router = RouterState()

    async with asyncio.timeout(REAL_TIMEOUT_S):
        async with build_container(
            _settings(tmp_path), launcher=launcher, probe=FakeProbe()
        ) as container:
            assert container.engines is not None
            await container.engines.ensure("router")

    assert order == ["notebook closed", "engines closing"]
    assert launcher.processes
    assert not any(process.alive for process in launcher.processes)


# ---------------------------------------------------------------- audit


def _lay_out(models_dir: Path, model_id: str) -> None:
    """A finished download, in the Hugging Face cache layout `HfModelFiles` reads: `refs/main`
    names a snapshot that holds the file (or Kokoro's two files)."""
    repo, file = split_model_id(model_id)
    folder = models_dir / _repo_folder(repo)
    (folder / "refs").mkdir(parents=True, exist_ok=True)
    (folder / "refs" / "main").write_text(COMMIT)
    snapshot = folder / "snapshots" / COMMIT
    snapshot.mkdir(parents=True, exist_ok=True)
    for name in [file] if file is not None else [KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE]:
        (snapshot / name).write_bytes(b"GGUF")


async def _within(seconds: float, condition: Callable[[], bool]) -> bool:
    """Whether `condition` holds within `seconds` (real time)."""
    loop = asyncio.get_running_loop()
    deadline = loop.time() + seconds
    while not condition():
        if loop.time() > deadline:
            return False
        await asyncio.sleep(0.02)
    return True


async def test_local_wiring_serves_what_the_models_folder_holds(tmp_path: Path) -> None:
    """At start, from the models folder under "José Pérez/voice tutor" (Review Focus 1): the
    router's preset lists Kokoro (model and `mmproj`) and the installed local chat model, and
    whisper.cpp starts on the recognition file a conversation would use."""
    models_dir = _models_dir(tmp_path)
    for model_id in (KOKORO, MEDIUM_CHAT.model_id, SMALL_Q8):
        _lay_out(models_dir, model_id)
    launcher = FakeLauncher()
    launcher.router = RouterState()

    async with (
        asyncio.timeout(REAL_TIMEOUT_S),
        build_container(_settings(tmp_path), launcher=launcher, probe=FakeProbe()) as container,
    ):
        engines = container.engines
        assert engines is not None
        await engines.ensure("router")
        await engines.ensure("recognition")
        recognition_port = _router_port(engines.base_url("recognition"))
        preset = (_data(tmp_path) / "run" / "models.ini").read_text(encoding="utf-8")

    assert preset == router_preset([_kokoro(models_dir), _chat(models_dir, MEDIUM_CHAT)])
    [whisper] = [started for started in launcher.started if started.engine == "recognition"]
    binary = executable(tmp_path / "engines", "whisper", windows=WINDOWS)
    # Task 9 ruling: whisper-server runs in the models folder, on a path relative to it.
    assert whisper.cwd == models_dir
    assert whisper.argv == whisper_argv(
        binary, port=recognition_port, model=_file(models_dir, SMALL_Q8).relative_to(models_dir)
    )


@pytest.mark.parametrize(
    ("key", "model_id", "engine"),
    [
        pytest.param(LOCAL_VOICE.key, KOKORO, "router", id="the-voice"),
        pytest.param("whispercpp-small-en-q8", SMALL_Q8, "recognition", id="recognition"),
    ],
)
async def test_a_download_from_settings_reaches_the_engines(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, key: str, model_id: str, engine: EngineName
) -> None:
    """Spec: "The preset is rewritten, and the router restarted, when the set of installed local
    models changes"; whisper.cpp starts on the recognition model. A model downloaded from
    Settings → Voice (where both tracks are downloadable in local mode, not only the first-run
    queue) must reach its engine without restarting the app: else the voice, or recognition,
    stays unavailable until the next start."""
    models_dir = _models_dir(tmp_path)

    async def downloaded(_files: HfModelFiles, model: str) -> None:
        await asyncio.sleep(0)
        _lay_out(models_dir, model)

    monkeypatch.setattr(HfModelFiles, "download", downloaded)
    launcher = FakeLauncher()
    launcher.router = RouterState()
    preset = _data(tmp_path) / "run" / "models.ini"

    def served() -> bool:
        if engine == "router":
            restarted = [started.engine for started in launcher.started].count("router") > 1
            return restarted and f"[{KOKORO_ALIAS}]" in preset.read_text(encoding="utf-8")
        whisper = str(_file(models_dir, SMALL_Q8).relative_to(models_dir))
        return any(
            started.engine == "recognition"
            and whisper in started.argv
            and started.cwd == models_dir
            for started in launcher.started
        )

    async with (
        asyncio.timeout(REAL_TIMEOUT_S),
        build_container(_settings(tmp_path), launcher=launcher, probe=FakeProbe()) as container,
    ):
        engines = container.engines
        assert engines is not None
        await engines.ensure("router")
        assert not served()  # nothing installed at start

        await container.speech.download(key, activate=True)
        while True:
            models = await container.speech.models()
            if next(m for m in models.models if m.model_id == model_id).state == "installed":
                break
            await asyncio.sleep(0.02)
        reached = await _within(3.0, served)
        states = {status.engine: status.state for status in engines.status()}

    assert reached, f"launched: {[(s.engine, s.argv[-1]) for s in launcher.started]}"
    assert states[engine] == "running"


async def test_health_questions_do_not_restart_a_given_up_engine(tmp_path: Path) -> None:
    """Review Focus 2: an engine that cannot start ends `failed` "after the backoff, never in a
    tight loop". Settings → Voice polls the speech models every second while a download runs
    (`use-speech.ts`), and reads the readiness on each visit: asking whether recognition runs,
    or how it is, must not launch the given-up binary again. Only a request that needs the
    engine tries again (spec: "the next request that needs it tries again")."""
    events: list[str] = []
    launcher = FakeLauncher(events)
    launcher.error = OSError(8, "Exec format error")
    supervisor = _supervisor(
        tmp_path, launcher, FakeProbe(), EngineModels(router=(), recognition=tmp_path / "x.bin")
    )
    stt = EnsuredGpuSpeechToText(InnerStt(events), supervisor)
    try:
        await supervisor.start()
        async with asyncio.timeout(REAL_TIMEOUT_S):
            assert await _within(
                REAL_TIMEOUT_S,
                lambda: {s.engine: s.state for s in supervisor.status()}["recognition"] == "failed",
            )
            given_up = events.count("launch recognition")
            answers = [await stt.running() for _ in range(5)]
            statuses = [await stt.status("x.bin") for _ in range(5)]
            after_questions = events.count("launch recognition")
            with pytest.raises(EngineUnavailable):
                await stt.transcribe(b"RIFF", "x.bin", 30.0)
            after_a_request = events.count("launch recognition")
    finally:
        await supervisor.aclose()

    assert given_up == GIVE_UP_FAILURES
    assert answers == [False] * 5
    assert {(status.reachable, status.model_ready) for status in statuses} == {(False, False)}
    assert all("Exec format error" in (status.detail or "") for status in statuses)
    assert after_questions == given_up, "each health question launched the binary again"
    assert after_a_request == given_up + 1


async def test_health_questions_answer_while_the_engine_starts(tmp_path: Path) -> None:
    """whisper.cpp may take a while to load its model (`START_TIMEOUT_S` allows 120 s), and the
    router to come up. Meanwhile the speech models (polled every second during a download) and
    the readiness must answer at once that the engine does not run yet, not wait for it."""
    launcher, probe = FakeLauncher(), FakeProbe()
    probe.up = False  # both engines are still starting
    supervisor = _supervisor(
        tmp_path,
        launcher,
        probe,
        EngineModels(router=(), recognition=tmp_path / "x.bin"),
        sleep=asyncio.sleep,
    )
    stt = EnsuredGpuSpeechToText(InnerStt([]), supervisor)
    tts = EnsuredTextToSpeech(InnerTts([]), supervisor)
    try:
        await supervisor.start()
        await _turns()
        answers: tuple[bool, ModelStatus, ModelStatus] | None = None
        with contextlib.suppress(TimeoutError):
            async with asyncio.timeout(1.0):
                answers = (await stt.running(), await stt.status("x.bin"), await tts.status(KOKORO))
    finally:
        await supervisor.aclose()

    assert answers is not None, "a health question waited for the engine to finish starting"
    running, recognition, voice = answers
    assert running is False
    assert (recognition.reachable, voice.reachable) == (False, False)


def _off_topic(message: str) -> list[str]:
    """Words for a Docker setup, wrong in the all-in-one app."""
    return [word for word in ("Speaches", "GPU", "VT_", "just ") if word in message]


async def test_a_too_big_model_in_a_conversation(tmp_path: Path) -> None:
    """Review Focus 3 through the realtime session, with b12556's own words for a model that
    died while it loaded: the conversation starts on "This computer" (its model asked to load),
    the reply shows the router's error with the hint, nothing speaks of Speaches or a GPU, the
    note is written when it ends, and the router stays running."""
    launcher = FakeLauncher()
    router = launcher.router = RouterState(
        chat_answer=(500, _llama_body(500, f"model name={MEDIUM_CHAT.alias} failed to load"))
    )
    events: list[ServerEvent] = []

    async def send(event: ServerEvent) -> None:
        events.append(event)

    async def send_audio(_pcm: bytes) -> None:
        return None

    def reply_failed() -> bool:
        return any(isinstance(e, ErrorEvent) and e.code == "llm_failed" for e in events)

    async with asyncio.timeout(REAL_TIMEOUT_S), _nobody_home() as docker:
        settings = _settings(tmp_path, docker.url)
        async with build_container(settings, launcher=launcher, probe=FakeProbe()) as container:
            engines = container.engines
            assert engines is not None
            session = ConversationSession(
                send=send,
                send_audio=send_audio,
                llm=container.llm,
                learner=container.learner,
                speech=container.speech,
                notebook=container.notebook,
            )
            assert await session.handle(SessionStart())
            assert await session.handle(InputText(text="Yesterday I goed to the park."))
            assert await _within(REAL_TIMEOUT_S, reply_failed)
            assert not await session.handle(SessionEnd())
            states = {status.engine: status.state for status in engines.status()}
        notes = sorted((tmp_path / "notes").rglob("*.md"))
    assert docker.connections == 0

    [ready] = [event for event in events if isinstance(event, SessionReady)]
    assert (ready.provider, ready.model) == ("This computer", MEDIUM_CHAT.alias)
    errors = [event for event in events if isinstance(event, ErrorEvent)]
    [failed] = [error for error in errors if error.code == "llm_failed"]
    assert "failed to load" in failed.message
    assert failed.message.endswith(HINT)
    assert {e.message: _off_topic(e.message) for e in errors} == {e.message: [] for e in errors}
    assert router.loads == [MEDIUM_CHAT.alias]
    assert states["router"] == "running"
    assert notes, "the conversation's note was not written"


async def _local_reply(container_llm: Any) -> str:
    models = await container_llm.session_models()
    return await _reply(models.conversation)


PROXY_VARIABLES = (
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
)


async def test_router_traffic_never_goes_through_a_proxy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Anti-goal: nothing but the app uses the engines. With a proxy configured (variables here;
    Windows' system proxy reaches httpx the same way, through `urllib.request.getproxies`), the
    calls to the loopback router (the voice, a reply, the local model list, the voices) go
    straight to it: through the proxy they fail, and carry the router's key out. A provider on
    the internet still goes through the proxy, as the learner's network needs."""
    async with _nobody_home() as proxy:
        for name in ("NO_PROXY", "no_proxy"):
            monkeypatch.delenv(name, raising=False)
        for name in PROXY_VARIABLES:
            monkeypatch.setenv(name, proxy.root)
        launcher = FakeLauncher()
        router = launcher.router = RouterState()
        outcomes: dict[str, str] = {}
        async with (
            asyncio.timeout(REAL_TIMEOUT_S),
            build_container(_settings(tmp_path), launcher=launcher, probe=FakeProbe()) as container,
        ):
            engines = container.engines
            assert engines is not None
            await engines.ensure("router")
            key = engines.router_key

            async def voices() -> None:
                listed = [voice.id for voice in await container.speech.voices(KOKORO)]
                assert listed == ["af_heart", "bm_george"], listed

            calls: dict[str, Callable[[], Awaitable[object]]] = {
                "the voice": lambda: container.speech.preview(
                    VoicePreview(model=KOKORO, voice="af_heart", speed=0.95)
                ),
                "the voices": voices,
                "a reply": lambda: _local_reply(container.llm),
                "the local models": lambda: container.llm.provider_models(ENVIRONMENT_PROVIDER_ID),
            }
            for name, call in calls.items():
                try:
                    await call()
                    outcomes[name] = "ok"
                except Exception as error:
                    outcomes[name] = str(getattr(error, "message", repr(error)))
            through_the_proxy = proxy.connections

            view = await container.llm.add_provider(
                ProviderCreate(
                    name="Elsewhere",
                    kind="openai_compatible",
                    base_url="http://models.example.test/v1",
                )
            )
            [elsewhere] = [p.id for p in view.providers if p.name == "Elsewhere"]
            with pytest.raises(ProviderError):
                await container.llm.provider_models(elsewhere)

    assert outcomes == dict.fromkeys(calls, "ok")
    assert through_the_proxy == 0
    assert key.encode() not in proxy.received
    assert proxy.connections > through_the_proxy, "the internet provider skipped the proxy"
    assert router.speech
    assert router.chats


async def test_the_router_key_goes_to_the_router_only(tmp_path: Path) -> None:
    """A saved provider on this computer too (LM Studio): the conversation on it sends its own
    key, never the router's, and no local model is loaded for it."""
    launcher = FakeLauncher()
    router = launcher.router = RouterState()
    async with (
        asyncio.timeout(REAL_TIMEOUT_S),
        _nobody_home() as lm_studio,
        build_container(_settings(tmp_path), launcher=launcher, probe=FakeProbe()) as container,
    ):
        engines = container.engines
        assert engines is not None
        await engines.ensure("router")
        view = await container.llm.add_provider(
            ProviderCreate(name="LM Studio", kind="openai_compatible", base_url=lm_studio.url)
        )
        [studio] = [p.id for p in view.providers if p.name == "LM Studio"]
        await container.llm.assign_task(
            "conversation", TaskInput(provider_id=studio, model="qwen3-4b")
        )
        models = await container.llm.session_models()
        with pytest.raises(ProviderError):
            await _reply(models.conversation)
        key = engines.router_key

    assert lm_studio.connections > 0
    assert b"/v1/chat/completions" in lm_studio.received
    assert key.encode() not in lm_studio.received
    assert (router.loads, router.chats) == ([], [])


# ---------------------------------------------------------------- Task 9 ruling: ASCII for whisper


async def test_recognition_gets_ascii_paths_from_the_models_folder(tmp_path: Path) -> None:
    """The official whisper-server.exe reads its arguments in the ANSI code page: a model path
    under "José Pérez" reached it as "Jos? P?rez", and it exited (0xC0000409, Windows CI). So it
    runs in the models folder and is only ever given paths relative to it, which are Hugging Face
    cache names (ASCII): on start (`-m`) and on `/load`, which a conversation's start asks for.
    Its transcriptions then work as before."""
    models_dir = _models_dir(tmp_path)
    for model_id in (KOKORO, SMALL_Q8):
        _lay_out(models_dir, model_id)
    launcher = FakeLauncher()
    launcher.router = RouterState()
    whisper = launcher.whisper = WhisperState()
    relative = _file(models_dir, SMALL_Q8).relative_to(models_dir)

    async with (
        asyncio.timeout(REAL_TIMEOUT_S),
        build_container(_settings(tmp_path), launcher=launcher, probe=FakeProbe()) as container,
    ):
        engines = container.engines
        assert engines is not None
        await engines.ensure("recognition")
        session = await container.speech.for_session()
        text = await container.speech.transcribe(b"RIFF....WAVE", 1.0, session.recognition)

    [started] = [launch for launch in launcher.started if launch.engine == "recognition"]
    assert started.cwd == models_dir
    assert str(relative) in started.argv
    assert [argument for argument in started.argv[1:] if not argument.isascii()] == []
    [load] = whisper.loads
    assert f"./{relative.as_posix()}".encode() in load
    assert "José".encode() not in load  # nor the absolute path
    assert (text, whisper.transcriptions) == ("Hello there.", 1)
