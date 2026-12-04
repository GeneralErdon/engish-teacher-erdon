"""Fakes for the first-run setup, the local chat models and the hardware report (plan Task 8):
the models folder, the engine supervisor, the hardware probe, and the real `LlmService` and
`SpeechService` of local mode over in-memory settings.

Not a test module: `conftest.py` registers it, so tests `import local_fakes` (pytest's importlib
mode puts no test folder on `sys.path`).

**One event log.** The folder and the supervisor append to the same list, so a test can check the
order of what happened: `download <id>`, `done <id>`, `delete <id>` and `models_changed`.

**The folder** behaves as `HfModelFiles(resume=True)` does where the services can tell:
- one download at a time, which `progress()` reports with its bytes, and `present()` never
  counts while it is being written;
- `cancel()` (the learner's Cancel) cancels the task that runs the download, as the adapter does,
  and removes its partial file; a download that fails, or whose task is cancelled otherwise (the
  api's shutdown), keeps its partial file, from which the next download of that model resumes.
With `hold`, every download stops half-way, at a gate, until the test calls `release()`.
"""

import asyncio
import itertools
from collections.abc import AsyncIterator, Callable, Collection
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from pydantic import SecretStr

from vt_api.domain.engines import EngineState
from vt_api.domain.llm import ProviderConfig, SavedLlmSettings, environment_config, resolve_task
from vt_api.domain.local_models import LOCAL_CHAT, LocalChatEntry
from vt_api.domain.speech import (
    CATALOG,
    DEFAULT_GPU_MODEL,
    LOCAL_BASE_Q8,
    LOCAL_VOICE,
    VoiceChoice,
    split_model_id,
)
from vt_api.ports.speech import ModelFiles
from vt_api.services.llm import LlmService
from vt_api.services.speech import SpeechService
from vt_contracts.llm import LlmTask, ProviderCreate, TaskInput
from vt_contracts.local import EngineStatus, GpuInfo
from vt_contracts.speech import DownloadProgress, ModelStatus, SpeechSettings, Voice

POLL_S = 0.001
POLLS = 5000
"""How often, and how many times, a test looks again for what it waits for: about 5 s, a guard
against a hang only (nothing here waits on the clock)."""

# ---------------------------------------------------------------- the models

SMALL_Q8 = DEFAULT_GPU_MODEL
"""The recognition default of local mode: `whispercpp-small-en-q8`."""
BASE_Q8 = LOCAL_BASE_Q8.model_id
KOKORO = LOCAL_VOICE.model_id
"""The voice: a whole repository (two files)."""
CHAT: dict[str, LocalChatEntry] = {entry.tier: entry for entry in LOCAL_CHAT}
"""The local chat tiers by tier: `CHAT["medium"].alias`."""
SMALL_Q8_KEY = "whispercpp-small-en-q8"
KOKORO_KEY = LOCAL_VOICE.key

_APPROX_MB = {
    **{entry.model_id: entry.approx_mb for entry in (*CATALOG, LOCAL_BASE_Q8, LOCAL_VOICE)},
    **{entry.model_id: entry.approx_mb for entry in LOCAL_CHAT},
}


def total_bytes(model_id: str) -> int:
    """What the folder reports as a download's total: its catalog size."""
    return _APPROX_MB.get(model_id, 1) * 1_000_000


# ---------------------------------------------------------------- waiting


async def eventually(condition: Callable[[], bool]) -> None:
    """Let the loop run until `condition` holds."""
    for _ in range(POLLS):
        if condition():
            return
        await asyncio.sleep(POLL_S)
    raise AssertionError("never happened")


async def turns(count: int = 50) -> None:
    """Let anything still pending happen (a download nobody asked for, say)."""
    for _ in range(count):
        await asyncio.sleep(0)


# ---------------------------------------------------------------- the models folder


@dataclass(eq=False)
class _Download:
    model_id: str
    task: asyncio.Task[Any]
    progress: DownloadProgress
    gate: asyncio.Event = field(default_factory=asyncio.Event)
    at_gate: bool = False
    by_learner: bool = False


class FakeFiles:
    """The models folder (`ModelFiles`), as `HfModelFiles(resume=True)` behaves: see the module
    docstring."""

    def __init__(self, log: list[str] | None = None, present: Collection[str] = ()) -> None:
        self.log: list[str] = log if log is not None else []
        self.models: set[str] = set(present)
        """Complete in the folder."""
        self.partial: set[str] = set()
        """What an unfinished download left, kept to resume from."""
        self.hold = False
        """Every download waits half-way for `release()`."""
        self.fail: dict[str, BaseException] = {}
        """A download of this model fails once, half-way, with this error."""
        self.downloads: list[str] = []
        """Every download asked for, in order."""
        self.cancels = 0
        """`cancel()` calls that stopped a download: the learner's Cancel."""
        self.interrupted: list[str] = []
        """Downloads whose task was cancelled without `cancel()`: the api's shutdown."""
        self.deleted: list[str] = []
        self._running: _Download | None = None

    # ModelFiles

    def progress(self) -> tuple[str, DownloadProgress] | None:
        running = self._running
        return None if running is None else (running.model_id, running.progress)

    async def download(self, model_id: str) -> None:
        if self._running is not None:  # the adapter downloads one model at a time
            raise AssertionError(f"{model_id} asked while {self._running.model_id} downloads")
        task = asyncio.current_task()
        assert task is not None
        total = total_bytes(model_id)
        running = _Download(model_id, task, DownloadProgress(done_bytes=0, total_bytes=total))
        self._running = running
        self.downloads.append(model_id)
        self.log.append(f"download {model_id}")
        try:
            await asyncio.sleep(0)
            running.progress = DownloadProgress(done_bytes=total // 2, total_bytes=total)
            self.partial.add(model_id)
            if self.hold:
                running.at_gate = True
                await running.gate.wait()
            error = self.fail.pop(model_id, None)
            if error is not None:
                raise error
            self.partial.discard(model_id)
            self.models.add(model_id)
            self.log.append(f"done {model_id}")
        except asyncio.CancelledError:
            if running.by_learner:
                self.partial.discard(model_id)
            else:
                self.interrupted.append(model_id)
            raise
        finally:
            self._running = None

    async def cancel(self) -> None:
        running = self._running
        if running is None:
            return
        self.cancels += 1
        running.by_learner = True
        running.task.cancel()
        await asyncio.wait({running.task})

    async def delete(self, model_id: str) -> None:
        self.deleted.append(model_id)
        self.log.append(f"delete {model_id}")
        self.models.discard(model_id)
        self.partial.discard(model_id)

    async def incomplete(self) -> set[str]:
        return set(self.partial)

    async def present(self, model_ids: Collection[str]) -> set[str]:
        writing = self._running.model_id if self._running is not None else None
        return {m for m in model_ids if m in self.models and m != writing}

    async def snapshot_path(self, model_id: str) -> str | None:
        repo, file = split_model_id(model_id)
        if file is None or model_id not in await self.present([model_id]):
            return None
        return f"models--{repo.replace('/', '--')}/snapshots/main/{file}"

    async def snapshot_dir(self, model_id: str) -> str | None:
        repo, file = split_model_id(model_id)
        if file is not None or model_id not in await self.present([model_id]):
            return None
        return f"models--{repo.replace('/', '--')}/snapshots/main"

    def cleanup(self) -> None:
        return None

    # the test's controls

    async def at_gate(self) -> str:
        """The model whose download waits for `release()` (with `hold`)."""
        await eventually(lambda: self._running is not None and self._running.at_gate)
        assert self._running is not None
        return self._running.model_id

    def release(self) -> None:
        """Let the download at the gate go on."""
        running = self._running
        assert running is not None
        assert running.at_gate
        running.at_gate = False
        running.gate.set()

    def release_all(self) -> None:
        """Stop holding: the download at the gate, if any, goes on, and so do later ones (a
        fixture's teardown, after a test that failed with one held)."""
        self.hold = False
        running = self._running
        if running is not None and running.at_gate:
            self.release()

    @property
    def downloading(self) -> str | None:
        return self._running.model_id if self._running is not None else None


# ---------------------------------------------------------------- the engines


class FakeSupervisor:
    """What the services ask of `EngineSupervisor`: `models_changed()` and `status()`.

    With `hold`, `models_changed()` stops the router and waits for `release()` before starting
    it again, as a restart with a new preset does: a cancel landing meanwhile leaves the router
    stopped (`interrupted`)."""

    def __init__(self, log: list[str] | None = None) -> None:
        self.log: list[str] = log if log is not None else []
        self.router: EngineState = "running"
        self.recognition: EngineState = "running"
        self.hold = False
        self.entered = 0
        self.completed = 0
        self.interrupted = 0
        self._release = asyncio.Event()

    async def models_changed(self) -> None:
        self.entered += 1
        if self.hold:
            self.router = "stopped"
            try:
                await self._release.wait()
            except asyncio.CancelledError:
                self.interrupted += 1
                raise
            self.router = "running"
        self.completed += 1
        self.log.append("models_changed")

    def release(self) -> None:
        self._release.set()

    def status(self) -> list[EngineStatus]:
        return [
            EngineStatus(engine="router", state=self.router),
            EngineStatus(engine="recognition", state=self.recognition),
        ]

    @property
    def settled(self) -> bool:
        """No `models_changed()` is in progress."""
        return self.entered == self.completed + self.interrupted


class FakeProbe:
    """The hardware (`SystemProbe`). `disk_paths` records the folders asked about."""

    def __init__(
        self,
        gpus: Collection[GpuInfo] = (),
        *,
        ram_mb: tuple[int, int] = (32768, 20000),
        disk_free_mb: int = 100_000,
    ) -> None:
        self.gpu_list = list(gpus)
        self.ram = ram_mb
        self.free_mb = disk_free_mb
        self.disk_paths: list[Path] = []

    async def gpus(self) -> list[GpuInfo]:
        return list(self.gpu_list)

    def ram_mb(self) -> tuple[int, int]:
        return self.ram

    def disk_free_mb(self, path: Path) -> int:
        self.disk_paths.append(path)
        return self.free_mb


# ---------------------------------------------------------------- the chat models

ROUTER_URL = "http://127.0.0.1:40001/v1"
ANTHROPIC_URL = "https://api.anthropic.com"
# Built, not literals: secret scanners flag key-like literals.
ROUTER_KEY = "rout" * 4
API_KEY = "fake" * 3 + "3456"

THIS_COMPUTER = environment_config(
    kind="openai_compatible",
    base_url=ROUTER_URL,
    model=CHAT["medium"].alias,
    api_key=SecretStr(ROUTER_KEY),
)
"""Local mode's environment provider, "This computer": the router, on the medium tier until the
learner picks another (Task 7 names it; the id is what counts here)."""


class MemoryLlmRepository:
    def __init__(self) -> None:
        self.saved: SavedLlmSettings | None = None

    async def load(self) -> SavedLlmSettings | None:
        return self.saved

    async def save(self, settings: SavedLlmSettings) -> None:
        self.saved = settings

    async def clear(self) -> None:
        self.saved = None


class _NoChatModel:
    """Nothing in the setup or the local models asks a chat model anything."""

    def stream(self, messages: Any, *, max_tokens: int | None = None) -> AsyncIterator[str]:
        raise AssertionError("no chat model is asked anything here")

    async def list_models(self) -> list[str]:
        raise AssertionError("no chat model is asked anything here")


def _no_chat_model(provider: ProviderConfig) -> _NoChatModel:
    return _NoChatModel()


def local_llm(repository: Any = None) -> LlmService:
    """The real service, with "This computer" as its environment provider."""
    ids = itertools.count(1)
    return LlmService(
        repository=repository if repository is not None else MemoryLlmRepository(),
        chat_models=_no_chat_model,
        environment=THIS_COMPUTER,
        new_id=lambda: f"p{next(ids)}",
    )


async def save_api_for_the_conversation(llm: LlmService) -> str:
    """What the first-run screen's "An API" path does through the existing routes: save a
    provider (its Test passed in the UI; nothing about it is stored) and give it the
    conversation. Returns the provider's id."""
    view = await llm.add_provider(
        ProviderCreate(name="Anthropic", kind="anthropic", base_url=ANTHROPIC_URL, api_key=API_KEY)
    )
    provider_id = next(p.id for p in view.providers if not p.from_environment)
    await llm.assign_task(
        "conversation", TaskInput(provider_id=provider_id, model="claude-opus-5-5")
    )
    return provider_id


async def task_on(llm: LlmService, task: LlmTask = "conversation") -> tuple[str, str]:
    """The provider id and model `task` resolves to now."""
    resolved = resolve_task(await llm.config(), task)
    return resolved.provider_id, resolved.config.model


# ---------------------------------------------------------------- speech

LOCAL_SPEECH_DEFAULTS = SpeechSettings(
    stt_model="Systran/faster-distil-whisper-small.en",
    stt_engine="whispercpp",
    stt_gpu_model=SMALL_Q8,
    tts_model=KOKORO,
    tts_voice="af_heart",
    tts_speed=0.95,
    max_turn_s=120,
)
"""Local mode's defaults: whisper.cpp small.en q8, Kokoro, af_heart (plan Task 7)."""

HEART = Voice(id="af_heart", name="Heart", accent="american", gender="female")


class MemorySpeechRepository:
    def __init__(self, saved: SpeechSettings | None = None) -> None:
        self.saved = saved

    async def load(self) -> SpeechSettings | None:
        return self.saved

    async def save(self, settings: SpeechSettings) -> None:
        self.saved = settings


class _StoppedWhisper:
    """whisper-server, not running: nothing here transcribes."""

    async def running(self) -> bool:
        return False

    async def load(self, model: str) -> None:
        raise AssertionError("nothing loads a model here")

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        raise AssertionError("nothing transcribes here")

    async def status(self, model: str) -> ModelStatus:
        return _status(model)


class _RouterVoices:
    """The router as the voice's model server: Kokoro's voices; it lists no installed models
    (local mode reads the folder instead)."""

    async def is_speaches(self) -> bool:
        return False

    async def installed(self) -> set[str]:
        return set()

    async def voices(self, model_id: str) -> list[Voice]:
        return [HEART] if model_id == KOKORO else []

    async def unload(self, model_id: str) -> None:
        return None


class _SilentVoice:
    async def synthesize(self, text: str, voice: VoiceChoice) -> AsyncIterator[bytes]:
        yield b"\x00\x00"

    async def status(self, model: str) -> ModelStatus:
        return _status(model)


def _status(model: str) -> ModelStatus:
    return ModelStatus(
        base_url="http://127.0.0.1:40002/v1",
        model=model,
        reachable=False,
        model_ready=False,
        detail=None,
    )


def local_speech(files: ModelFiles, repository: Any = None) -> SpeechService:
    """The real service in local mode, over `files` (shared with the setup)."""
    whisper = _StoppedWhisper()
    return SpeechService(
        repository=repository if repository is not None else MemorySpeechRepository(),
        stt=whisper,
        tts=_SilentVoice(),
        recognition_server=_RouterVoices(),
        voice_server=_RouterVoices(),
        files=files,
        defaults=LOCAL_SPEECH_DEFAULTS,
        gpu_stt=whisper,
        mode="local",
    )
