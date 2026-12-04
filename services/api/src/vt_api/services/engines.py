"""The engines of local mode, started and watched by the api (spec: "The engine supervisor").

Two engines run on loopback ports chosen once, when the api starts:
- **the router**, `llama-server` in router mode: the tutor's voice (Kokoro) and any local chat
  model, listed in `run_dir/models.ini`. Its key is new for every api start and reaches it, and the
  model instances it spawns, through the environment;
- **recognition**, `whisper-server`, when a speech recognition model is installed.

An engine that crashes, or does not answer its health check in time, is started again after
1, 2, 4, 8, 16 then 30 s. Five failures within ten minutes give it up (`failed`), until a request
that needs it (`ensure`) tries once more. Starts, stops and restarts asked for by the api itself
(new models) are not failures. `aclose()` stops everything: no engine outlives the api.
"""

import asyncio
import logging
import secrets
import sys
import time
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import suppress
from dataclasses import dataclass, field
from pathlib import Path

from vt_api.domain.engines import (
    START_TIMEOUT_S,
    EngineName,
    EngineState,
    FailureWindow,
    PresetPathError,
    RouterModel,
    backoff_s,
    executable,
    llama_argv,
    llama_env,
    router_preset,
    whisper_argv,
)
from vt_api.domain.llm import ProviderError
from vt_api.domain.local_models import LOCAL_CHAT
from vt_api.domain.speech import (
    KOKORO_ALIAS,
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_VOICE,
    VoiceChoice,
)
from vt_api.ports.engines import EngineProcess, HealthProbe, ProcessLauncher
from vt_api.ports.speech import GpuSpeechToText, ModelFiles, TextToSpeech
from vt_contracts.local import EngineStatus
from vt_contracts.speech import ModelStatus

logger = logging.getLogger(__name__)

PRESET_FILE = "models.ini"
HEALTH_POLL_S = 0.25
STOP_GRACE_S = 5.0
"""How long a terminated engine may take to exit before it is killed."""
_STOP_POLL_S = 0.1
_HEALTH_PATH: dict[EngineName, str] = {"router": "/health", "recognition": "/v1/health"}
_NO_MODEL = "The recognition engine has no model: install a speech recognition model."
_NAMES: dict[EngineName, str] = {"recognition": "Speech recognition", "router": "The tutor's voice"}


@dataclass(frozen=True, slots=True)
class EngineModels:
    """What the engines should serve now."""

    router: tuple[RouterModel, ...]
    """Kokoro first, then the installed local chat models."""
    recognition: Path | None
    """The selected whisper.cpp file, when it is installed."""


class EngineUnavailable(ProviderError):  # noqa: N818 (a condition, like EngineUnreachable)
    """An engine a request needs is not running and could not be started."""

    def __init__(self, engine: EngineName, message: str) -> None:
        super().__init__("unavailable", message)
        self.engine: EngineName = engine


@dataclass(frozen=True, slots=True)
class _Launch:
    binary: Path
    argv: tuple[str, ...]
    env: dict[str, str] | None
    cwd: Path | None = None


class _StartFailedError(Exception):
    def __init__(self, message: str) -> None:
        super().__init__(message)
        self.message = message


@dataclass(eq=False)
class _Engine:
    name: EngineName
    port: int
    log_file: Path
    lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    state: EngineState = "stopped"
    message: str | None = None
    launch: _Launch | None = None
    """What it runs; None when there is nothing to run (no recognition model)."""
    blocked: str | None = None
    """Why it cannot run at all (a model path the preset cannot hold)."""
    process: EngineProcess | None = None
    exited: asyncio.Task[int] | None = None
    runner: asyncio.Task[None] | None = None
    failures: int = 0
    """Failures since the last healthy start: the backoff step."""
    window: FailureWindow = field(default_factory=FailureWindow)
    last_error: str | None = None
    backing_off: bool = False
    wake: asyncio.Event = field(default_factory=asyncio.Event)
    """Cuts a backoff short: a request needs the engine now."""
    finished: int = 0
    """Attempts ended, whatever their outcome."""
    generation: int = 0
    """Bumped by every stop on purpose: a waiting request follows the engine's next life."""
    changed: asyncio.Event = field(default_factory=asyncio.Event)
    """Set (and replaced) whenever an attempt ends, a stop ends or a new life starts."""

    def notify(self) -> None:
        changed, self.changed = self.changed, asyncio.Event()
        changed.set()


def _running(e: _Engine) -> bool:
    """Read anew after an `await`: another task may have changed it."""
    return e.state == "running"


class EngineSupervisor:
    def __init__(
        self,
        *,
        engines_dir: Path,
        run_dir: Path,
        log_dir: Path,
        models: Callable[[], Awaitable[EngineModels]],
        launcher: ProcessLauncher,
        probe: HealthProbe,
        port: Callable[[], int],
        new_key: Callable[[], str] = lambda: secrets.token_urlsafe(32),
        clock: Callable[[], float] = time.monotonic,
        sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
        windows: bool = sys.platform == "win32",
        recognition_root: Path | None = None,
    ) -> None:
        """`recognition_root`: the models folder. whisper-server runs there and is given its
        model's path relative to it, which is ASCII: on Windows it reads its arguments in the
        system's code page, so a user folder like `José Pérez` would not reach it."""
        self._recognition_root = recognition_root
        self._engines_dir = engines_dir
        self._run_dir = run_dir
        self._models = models
        self._launcher = launcher
        self._probe = probe
        self._clock = clock
        self._sleep = sleep
        self._windows = windows
        # Fixed for the api's life: the adapters keep their URLs and key across restarts.
        self._engines: dict[EngineName, _Engine] = {
            "router": _Engine("router", port(), log_dir / "router.log"),
            "recognition": _Engine("recognition", port(), log_dir / "recognition.log"),
        }
        self._key = new_key()
        self._preset_text: str | None = None
        self._closed = False

    def base_url(self, engine: EngineName) -> str:
        return f"http://127.0.0.1:{self._engines[engine].port}"

    @property
    def router_key(self) -> str:
        return self._key

    async def start(self) -> None:
        """Start the router, and recognition when a model is installed. Returns at once: the
        engines come up in the background, and `ensure` waits for one."""
        models = await self._models()
        router, recognition = self._engines["router"], self._engines["recognition"]
        self._set_router(models)
        self._set_recognition(models)
        if self._closed:
            return
        if router.blocked is not None:
            self._block(router)
        else:
            self._spawn(router)
        if recognition.launch is not None:
            self._spawn(recognition)

    async def models_changed(self) -> None:
        """The installed or selected models changed: restart what serves them, only if it must."""
        if self._closed:
            return
        models = await self._models()
        router = self._engines["router"]
        spawned: list[tuple[_Engine, int]] = []
        async with router.lock:
            if self._set_router(models) and not self._closed:
                await self._stop(router)
                if self._closing():  # aclose() ran during the stop
                    return
                if router.blocked is not None:
                    self._block(router)
                else:
                    spawned.append((router, router.finished))
                    self._spawn(router)
        recognition = self._engines["recognition"]
        async with recognition.lock:
            changed = self._set_recognition(models)
            if self._closing():  # aclose() ran while this waited
                return
            if recognition.launch is None:
                await self._stop(recognition)
            elif changed or recognition.state == "stopped":
                await self._stop(recognition)
                if not self._closing():
                    spawned.append((recognition, recognition.finished))
                    self._spawn(recognition)
        for e, finished in spawned:  # what is downloaded is served once this returns
            await self._first_attempt(e, finished)

    async def ensure(self, engine: EngineName) -> None:
        """Return once `engine` runs. A stopped or given-up engine gets one more try now."""
        e = self._engines[engine]
        if e.state == "running":
            return
        if self._closed:
            raise EngineUnavailable(engine, f"The {engine} engine is stopped: the api is closing.")
        if e.blocked is not None:
            raise EngineUnavailable(engine, e.blocked)
        if e.launch is None:
            raise EngineUnavailable(engine, _NO_MODEL)
        if e.runner is not None and not e.runner.done():
            await self._next_attempt(e)
            return
        async with e.lock:
            if _running(e):  # another ensure() started it meanwhile
                return
            if self._closing():
                raise EngineUnavailable(
                    engine, f"The {engine} engine is stopped: the api is closing."
                )
            if e.runner is not None and not e.runner.done():
                await self._next_attempt(e)
                return
            before = e.state, e.message
            try:
                await self._attempt(e)
            except _StartFailedError as failure:
                e.state, e.message, e.last_error = "failed", failure.message, failure.message
                raise EngineUnavailable(engine, failure.message) from None
            except asyncio.CancelledError:  # the request went away: no engine without a runner
                await asyncio.shield(self._stop_process(e))
                e.state, e.message = before
                raise
            e.failures = 0
            e.runner = asyncio.create_task(self._run(e, healthy=True), name=f"engine-{engine}")

    def status(self) -> list[EngineStatus]:
        return [self.engine_status(name) for name in self._engines]

    def why_not_running(self, engine: EngineName) -> str:
        """In words for the learner: why `engine` does not answer now."""
        e = self._engines[engine]
        if e.state == "failed" and e.message:
            return e.message
        if e.launch is None and e.blocked is None and engine == "recognition":
            return _NO_MODEL
        if e.state == "starting" and e.last_error:
            return f"{e.last_error} Starting it again."
        return f"{_NAMES[engine]} is {e.state} on this computer."

    def engine_status(self, engine: EngineName) -> EngineStatus:
        e = self._engines[engine]
        return EngineStatus(
            engine=e.name, state=e.state, message=e.message if e.state == "failed" else None
        )

    async def aclose(self) -> None:
        """Stop every engine (terminate, then kill after 5 s) and never start one again."""
        self._closed = True
        await asyncio.gather(*(self._stop(e) for e in self._engines.values()))

    def _closing(self) -> bool:
        return self._closed

    # ------------------------------------------------------------------ what each engine runs

    def _set_router(self, models: EngineModels) -> bool:
        """Write the preset if it changed. Returns whether the router must restart."""
        router = self._engines["router"]
        try:
            text = router_preset(models.router)
        except PresetPathError as error:
            changed = router.blocked != str(error)
            router.blocked, router.launch = str(error), None
            return changed
        changed = text != self._preset_text or router.blocked is not None
        router.blocked = None
        preset = self._run_dir / PRESET_FILE
        if changed:
            self._run_dir.mkdir(parents=True, exist_ok=True)
            preset.write_text(text, encoding="utf-8")
            self._preset_text = text
        binary = executable(self._engines_dir, "llama", windows=self._windows)
        router.launch = _Launch(
            binary,
            tuple(llama_argv(binary, port=router.port, preset=preset)),
            llama_env(self._key),
        )
        return changed

    def _set_recognition(self, models: EngineModels) -> bool:
        """Returns whether recognition's model changed."""
        recognition = self._engines["recognition"]
        launch = None
        if models.recognition is not None:
            binary = executable(self._engines_dir, "whisper", windows=self._windows)
            model, cwd = models.recognition, None
            root = self._recognition_root
            if root is not None and model.is_relative_to(root):
                model, cwd = model.relative_to(root), root
            argv = whisper_argv(binary, port=recognition.port, model=model)
            launch = _Launch(binary, tuple(argv), None, cwd)
        changed = launch != recognition.launch
        recognition.launch = launch
        return changed

    def _block(self, e: _Engine) -> None:
        e.state, e.message, e.last_error = "failed", e.blocked, e.blocked
        logger.warning("The %s engine cannot start: %s", e.name, e.blocked)

    # ------------------------------------------------------------------ running

    def _spawn(self, e: _Engine) -> None:
        """Start the engine's life anew: a start asked for by the api, not a failure."""
        e.failures = 0
        e.window.reset()
        e.state, e.message = "starting", None
        e.runner = asyncio.create_task(self._run(e, healthy=False), name=f"engine-{e.name}")
        e.notify()

    async def _run(self, e: _Engine, *, healthy: bool) -> None:
        """Run, watch and restart one engine until it is stopped or given up."""
        while True:
            if not healthy:
                try:
                    await self._attempt(e)
                except _StartFailedError as failure:
                    if self._failed(e, failure.message):
                        return
                    await self._backoff(e)
                    continue
            healthy = False
            e.failures = 0
            exited = e.exited
            assert exited is not None  # noqa: S101 (set by every healthy attempt)
            await asyncio.wait({exited})  # never cancels the wait itself
            code = exited.result()
            e.process, e.exited = None, None
            binary = e.launch.binary if e.launch is not None else e.name
            if self._failed(e, f"{e.name} exited with status {code} ({binary}). See {e.log_file}."):
                return
            await self._backoff(e)

    async def _attempt(self, e: _Engine) -> None:
        """Launch the engine and wait for its health check. Raises `_StartFailedError`."""
        launch = e.launch
        assert launch is not None  # noqa: S101 (only engines with something to run start)
        e.state, e.message = "starting", None
        try:
            try:
                process = await self._launcher.start(
                    launch.argv, log_file=e.log_file, env=launch.env, cwd=launch.cwd
                )
            except OSError as error:
                raise _StartFailedError(
                    f"{e.name} could not start ({launch.binary}): {error}. See {e.log_file}."
                ) from error
            e.process = process
            e.exited = asyncio.ensure_future(process.wait())
            if self._closed:  # aclose() ran while it was launched
                await self._stop_process(e)
                raise _StartFailedError(f"The {e.name} engine is stopped: the api is closing.")
            await self._wait_healthy(e, launch)
            e.state = "running"
        finally:
            e.finished += 1
            e.notify()

    async def _wait_healthy(self, e: _Engine, launch: _Launch) -> None:
        url = self.base_url(e.name) + _HEALTH_PATH[e.name]
        key = self._key if e.name == "router" else None
        deadline = self._clock() + START_TIMEOUT_S
        while not await self._probe.healthy(url, key):
            exited = e.exited
            if exited is not None and exited.done():
                e.process, e.exited = None, None
                raise _StartFailedError(
                    f"{e.name} exited with status {exited.result()} before it answered "
                    f"({launch.binary}). See {e.log_file}."
                )
            if self._clock() >= deadline:
                await self._stop_process(e)
                raise _StartFailedError(
                    f"{e.name} did not answer within {START_TIMEOUT_S:.0f} s ({launch.binary}). "
                    f"See {e.log_file}."
                )
            await self._sleep(HEALTH_POLL_S)

    def _failed(self, e: _Engine, message: str) -> bool:
        """Count a failure. Returns True when the engine is given up."""
        now = self._clock()
        e.window.record(now)
        e.failures += 1
        e.last_error = message
        if e.window.given_up(now):
            e.state, e.message = "failed", message
            logger.warning("Gave up the %s engine after repeated failures: %s", e.name, message)
            return True
        e.state, e.message = "starting", None
        logger.warning("%s Restarting it in %.0f s.", message.rstrip("."), backoff_s(e.failures))
        return False

    async def _backoff(self, e: _Engine) -> None:
        e.backing_off = True
        sleeper = asyncio.ensure_future(self._sleep(backoff_s(e.failures)))
        waker = asyncio.ensure_future(e.wake.wait())
        try:
            await asyncio.wait({sleeper, waker}, return_when=asyncio.FIRST_COMPLETED)
        finally:
            e.backing_off = False
            e.wake.clear()
            for waiting in (sleeper, waker):
                waiting.cancel()
            await asyncio.wait({sleeper, waker})

    async def _first_attempt(self, e: _Engine, finished: int) -> None:
        """Wait until the engine's new life has made its first attempt (or stopped)."""
        while e.finished == finished and not self._closing():
            runner = e.runner
            if runner is None or runner.done():
                return
            await e.changed.wait()

    async def _next_attempt(self, e: _Engine) -> None:
        """Wait for the start in progress (cut a backoff short); raise if it fails. An engine
        restarted on purpose meanwhile (new models) is followed into its new life."""
        generation, finished = e.generation, e.finished
        if e.backing_off:
            e.wake.set()
        while True:
            changed = e.changed
            if _running(e):
                return
            if self._closing() or e.launch is None:
                break
            if e.generation != generation:
                if e.runner is not None and not e.runner.done():  # its new life began
                    generation, finished = e.generation, e.finished
            elif e.finished > finished:  # an attempt of this life ended, not running
                break
            await changed.wait()
        raise EngineUnavailable(e.name, e.last_error or f"The {e.name} engine is not running.")

    # ------------------------------------------------------------------ stopping

    async def _stop(self, e: _Engine) -> None:
        """Stop the engine on purpose: its runner first, so the exit is not a failure."""
        e.generation += 1
        if e.blocked is None:  # from now on no request may use it
            e.state, e.message = "stopped", None
        runner, e.runner = e.runner, None
        if runner is not None and runner is not asyncio.current_task():
            runner.cancel()
            await asyncio.wait({runner})
        await self._stop_process(e)
        if e.blocked is None:
            e.state, e.message = "stopped", None
        e.notify()

    async def _stop_process(self, e: _Engine) -> None:
        process, exited = e.process, e.exited  # set and cleared together
        if process is None or exited is None:
            return
        if not exited.done():
            with suppress(ProcessLookupError):  # it exited meanwhile
                process.terminate()
            deadline = self._clock() + STOP_GRACE_S
            while not exited.done() and self._clock() < deadline:
                await self._sleep(_STOP_POLL_S)
            if not exited.done():
                with suppress(ProcessLookupError):
                    process.kill()
        await asyncio.wait({exited})
        e.process, e.exited = None, None


# ---------------------------------------------------------------- what local mode serves


async def local_engine_models(
    *, files: ModelFiles, models_dir: Path, recognition_model: Callable[[], Awaitable[str]]
) -> EngineModels:
    """What the engines serve, from what the models folder holds now: Kokoro first, then each
    installed local chat model in `LOCAL_CHAT` order, and the whisper.cpp file a conversation
    would use."""
    chosen = await recognition_model()
    present = await files.present({LOCAL_VOICE.model_id, chosen, *(e.model_id for e in LOCAL_CHAT)})
    router: list[RouterModel] = []
    if LOCAL_VOICE.model_id in present and (
        snapshot := await files.snapshot_dir(LOCAL_VOICE.model_id)
    ):
        folder = models_dir / snapshot
        router.append(
            RouterModel(KOKORO_ALIAS, folder / KOKORO_MODEL_FILE, folder / KOKORO_MMPROJ_FILE)
        )
    for entry in LOCAL_CHAT:
        if entry.model_id in present and (path := await files.snapshot_path(entry.model_id)):
            router.append(RouterModel(entry.alias, models_dir / path))
    recognition = None
    if chosen in present and (path := await files.snapshot_path(chosen)):
        recognition = models_dir / path
    return EngineModels(router=tuple(router), recognition=recognition)


# ---------------------------------------------------------------- engines started on demand


def _not_running(
    supervisor: EngineSupervisor, engine: EngineName, model: str
) -> ModelStatus | None:
    """What a health question answers while the engine does not run: its state, at once, without
    starting it (a given-up binary is tried again only by a request that needs it)."""
    status = supervisor.engine_status(engine)
    if status.state == "running":
        return None
    base_url = supervisor.base_url(engine) + "/v1"
    detail = supervisor.why_not_running(engine)
    return ModelStatus(
        base_url=base_url, model=model, reachable=False, model_ready=False, detail=detail
    )


class EnsuredGpuSpeechToText:
    """whisper.cpp in local mode: a request (load, transcribe) first makes sure recognition
    runs, starting a stopped engine. Health and status questions answer from the engine's state
    at once: they never wait for it, nor start it."""

    def __init__(self, inner: GpuSpeechToText, supervisor: EngineSupervisor) -> None:
        self._inner = inner
        self._supervisor = supervisor

    async def transcribe(self, wav: bytes, model: str, timeout_s: float) -> str:
        await self._supervisor.ensure("recognition")
        return await self._inner.transcribe(wav, model, timeout_s)

    async def load(self, model: str) -> None:
        await self._supervisor.ensure("recognition")
        await self._inner.load(model)

    async def running(self) -> bool:
        if self._supervisor.engine_status("recognition").state != "running":
            return False
        return await self._inner.running()

    async def status(self, model: str) -> ModelStatus:
        return _not_running(self._supervisor, "recognition", model) or await self._inner.status(
            model
        )


class EnsuredTextToSpeech:
    """The voice in local mode: the router is made sure to run before each sentence."""

    def __init__(self, inner: TextToSpeech, supervisor: EngineSupervisor) -> None:
        self._inner = inner
        self._supervisor = supervisor

    async def synthesize(self, text: str, voice: VoiceChoice) -> AsyncIterator[bytes]:
        await self._supervisor.ensure("router")
        async for chunk in self._inner.synthesize(text, voice):
            yield chunk

    async def status(self, model: str) -> ModelStatus:
        return _not_running(self._supervisor, "router", model) or await self._inner.status(model)
