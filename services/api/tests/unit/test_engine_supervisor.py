"""The engine supervisor (spec: "The api: local mode" → "The engine supervisor"; plan Task 5).

It starts `llama-server` in router mode and `whisper-server`, waits for their health checks,
restarts a crashed engine with backoff, gives up after five failures in ten minutes, and stops
everything when the api ends: no engine outlives it (anti-goal).

The tests drive it with fakes:
- a launcher whose processes run until the test ends them, die at once, ignore `terminate`, or
  cannot start at all (`OSError`);
- a probe that answers "healthy" after a given number of calls to a live process, or never;
- a clock that only the injected sleep moves. The fake sleep moves it and yields to the loop, so
  backoffs, health waits and the 5 s grace of `aclose` take no real time.

Nothing here waits on the real clock: every supervisor call runs under a short real timeout, a
guard against a hang.
"""

import asyncio
import contextlib
import functools
import itertools
from collections.abc import AsyncIterator, Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass, field, replace
from itertools import pairwise
from pathlib import Path
from typing import Any, Literal, get_args

import pytest

from vt_api.domain.engines import (
    GIVE_UP_FAILURES,
    START_TIMEOUT_S,
    EngineName,
    EngineState,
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
from vt_api.services.engines import EngineModels, EngineSupervisor, EngineUnavailable
from vt_contracts.local import EngineStatus

ENGINES: tuple[EngineName, ...] = ("router", "recognition")
"""In the order `status()` lists them."""

REAL_TIMEOUT_S = 10.0
"""A guard against a hang only: every wait in these tests is on the fake clock."""

TURNS = 50_000
"""Loop turns `eventually` allows (a health timeout alone polls for 120 fake seconds)."""

SETTLE_TURNS = 500
"""Loop turns that let anything still pending happen (a restart nobody asked for, say)."""

EPS = 1e-6
"""The fake clock adds floats; a gap of exactly 1 s may read as 0.9999999999999."""

# Review Focus 1: a data folder with spaces and accents travels as it is, one argv element.
MODELS = Path("/home/José Pérez/.local/share/voice tutor/models")
KOKORO = RouterModel(
    alias="kokoro",
    model=MODELS / "Kokoro-82M-F32.gguf",
    mmproj=MODELS / "mmproj-Kokoro-82M-F16.gguf",
)
CHAT = RouterModel(alias="chat-medium", model=MODELS / "gemma-3-4b-it-Q4_K_M.gguf")
SMALL_EN = MODELS / "ggml-small.en-q8_0.bin"
BASE_EN = MODELS / "ggml-base.en-q8_0.bin"

EVERYTHING = EngineModels(router=(KOKORO, CHAT), recognition=SMALL_EN)
ROUTER_ONLY = EngineModels(router=(KOKORO,), recognition=None)

EXEC_FORMAT = OSError(8, "Exec format error")


# ---------------------------------------------------------------- fakes


@dataclass(frozen=True)
class Plan:
    """How one launch of an engine behaves."""

    ready_after: int | None = 0
    """Probe calls answered "not yet" before the process is healthy; `None`: never healthy."""
    exits_at_once: int | None = None
    """The process ends as soon as it starts, with this code (a missing `libgomp`: 127)."""
    ignores_terminate: bool = False


type Launch = Plan | OSError
"""A launch's plan, or the error `start` raises instead (the binary cannot start)."""


class FakeClock:
    def __init__(self) -> None:
        self.now = 1_000.0

    def __call__(self) -> float:
        return self.now


@dataclass(frozen=True)
class Attempt:
    """One call to `ProcessLauncher.start`, including those that raised."""

    engine: EngineName
    argv: list[str]
    env: dict[str, str] | None
    log_file: Path
    at: float
    preset: str | None
    """For the router: the preset file's text when it was launched."""
    cwd: Path | None = None
    """The working folder it was started in; `None`: the api's."""


class FakeProcess:
    def __init__(self, engine: EngineName, pid: int, plan: Plan, clock: FakeClock) -> None:
        self.engine = engine
        self.pid = pid
        self.plan = plan
        self.health_calls = 0
        self.returncode: int | None = None
        self.terminated_at: float | None = None
        self.killed_at: float | None = None
        self._clock = clock
        self._ended = asyncio.Event()
        if plan.exits_at_once is not None:
            self.exit(plan.exits_at_once)

    @property
    def alive(self) -> bool:
        return self.returncode is None

    async def wait(self) -> int:
        await self._ended.wait()
        assert self.returncode is not None
        return self.returncode

    def terminate(self) -> None:
        if self.terminated_at is None:
            self.terminated_at = self._clock()
        if not self.plan.ignores_terminate:
            self.exit(-15)

    def kill(self) -> None:
        if self.killed_at is None:
            self.killed_at = self._clock()
        self.exit(-9)

    def exit(self, code: int) -> None:
        """The process ends: a crash, when a test calls it."""
        if self.returncode is None:
            self.returncode = code
            self._ended.set()


def _engine_of(argv: Sequence[str]) -> EngineName:
    name = Path(argv[0]).name
    if name.startswith("llama-server"):
        return "router"
    assert name.startswith("whisper-server"), argv
    return "recognition"


def _preset_of(argv: Sequence[str], cwd: Path | None = None) -> str | None:
    if "--models-preset" not in argv:
        return None
    path = (cwd or Path.cwd()) / argv[list(argv).index("--models-preset") + 1]
    return path.read_text(encoding="utf-8") if path.exists() else None


class FakeLauncher:
    def __init__(self, clock: FakeClock) -> None:
        self.clock = clock
        self.plans: dict[EngineName, list[Launch]] = {"router": [], "recognition": []}
        """The next launches' plans, in order; when empty, `default` applies."""
        self.default: dict[EngineName, Launch] = {"router": Plan(), "recognition": Plan()}
        self.attempts: list[Attempt] = []
        self.processes: list[FakeProcess] = []
        self.overlaps: list[EngineName] = []
        """Engines launched while a process of the same engine still ran (a port clash)."""
        self.gate: asyncio.Event | None = None
        """When given, a launch waits for it before its process exists (a slow start)."""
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
        engine = _engine_of(argv)
        self.attempts.append(
            Attempt(
                engine=engine,
                argv=list(argv),
                env=None if env is None else dict(env),
                log_file=log_file,
                at=self.clock(),
                preset=_preset_of(argv, cwd) if engine == "router" else None,
                cwd=cwd,
            )
        )
        if self.gate is not None:
            await self.gate.wait()
        if any(process.alive for process in self.launched(engine)):
            self.overlaps.append(engine)
        plan = self.plans[engine].pop(0) if self.plans[engine] else self.default[engine]
        if isinstance(plan, OSError):
            raise plan.with_traceback(None)
        process = FakeProcess(engine, next(self._pids), plan, self.clock)
        self.processes.append(process)
        return process

    def attempts_of(self, engine: EngineName) -> list[Attempt]:
        return [attempt for attempt in self.attempts if attempt.engine == engine]

    def launched(self, engine: EngineName) -> list[FakeProcess]:
        return [process for process in self.processes if process.engine == engine]

    def latest(self, engine: EngineName) -> FakeProcess:
        return self.launched(engine)[-1]


@dataclass(frozen=True)
class ProbeCall:
    engine: EngineName | None
    url: str
    api_key: str | None
    state: EngineState | None
    """The engine's state in `status()` while it was being probed."""


class FakeProbe:
    """Healthy once the engine's latest process is alive and has been asked more than its
    plan's `ready_after` times."""

    def __init__(self, launcher: FakeLauncher) -> None:
        self.launcher = launcher
        self.supervisor: EngineSupervisor | None = None
        self.calls: list[ProbeCall] = []

    async def healthy(self, url: str, api_key: str | None = None) -> bool:
        await asyncio.sleep(0)  # a real probe awaits the network
        assert self.supervisor is not None
        engine = next(
            (e for e in ENGINES if url.startswith(self.supervisor.base_url(e) + "/")), None
        )
        states = {status.engine: status.state for status in self.supervisor.status()}
        self.calls.append(
            ProbeCall(engine, url, api_key, None if engine is None else states[engine])
        )
        if engine is None or not self.launcher.launched(engine):
            return False
        process = self.launcher.latest(engine)
        if not process.alive:
            return False
        process.health_calls += 1
        ready_after = process.plan.ready_after
        return ready_after is not None and process.health_calls > ready_after

    def calls_of(self, engine: EngineName) -> list[ProbeCall]:
        return [call for call in self.calls if call.engine == engine]


@dataclass(frozen=True)
class Slept:
    seconds: float
    at: float
    launches: dict[EngineName, int]
    """How many times each engine had been launched (or tried) when this sleep began."""


class FakeSleep:
    """Moves the fake clock instead of waiting, then yields to the loop once."""

    def __init__(self, clock: FakeClock, launcher: FakeLauncher) -> None:
        self.clock = clock
        self.launcher = launcher
        self.calls: list[Slept] = []
        self.hold_next = False
        """The next sleep waits until it is cancelled (a backoff caught by `aclose`)."""
        self.holding: asyncio.Event | None = None
        self.cancelled: list[float] = []

    async def __call__(self, seconds: float) -> None:
        launches = {engine: len(self.launcher.attempts_of(engine)) for engine in ENGINES}
        self.calls.append(Slept(seconds, self.clock(), launches))
        if self.hold_next:
            self.hold_next = False
            self.holding = asyncio.Event()
            try:
                await self.holding.wait()
            except asyncio.CancelledError:
                self.cancelled.append(seconds)
                raise
        self.clock.now += seconds
        await asyncio.sleep(0)

    def before_each_launch(self, engine: EngineName) -> list[float | None]:
        """The last sleep before each relaunch of `engine` (its second launch onwards)."""
        count = len(self.launcher.attempts_of(engine))
        return [
            next(
                (slept.seconds for slept in reversed(self.calls) if slept.launches[engine] == n),
                None,
            )
            for n in range(1, count)
        ]


class FakePorts:
    def __init__(self) -> None:
        self.given: list[int] = []

    def __call__(self) -> int:
        self.given.append(40_001 + len(self.given))
        return self.given[-1]


class FakeKeys:
    def __init__(self) -> None:
        self.given: list[str] = []

    def __call__(self) -> str:
        self.given.append(f"router-key-{len(self.given) + 1}")
        return self.given[-1]


class FakeModels:
    def __init__(self, models: EngineModels) -> None:
        self.current = models
        self.calls = 0
        self.gate: asyncio.Event | None = None
        """When given, reading the models waits for it (a slow database)."""

    async def __call__(self) -> EngineModels:
        self.calls += 1
        await asyncio.sleep(0)
        if self.gate is not None:
            await self.gate.wait()
        return self.current


# ---------------------------------------------------------------- the harness


async def within[T](awaitable: Awaitable[T]) -> T:
    async with asyncio.timeout(REAL_TIMEOUT_S):
        return await awaitable


async def eventually(condition: Callable[[], bool], what: str) -> None:
    for _ in range(TURNS):
        if condition():
            return
        await asyncio.sleep(0)
    pytest.fail(f"never happened: {what}")


async def settle() -> None:
    for _ in range(SETTLE_TURNS):
        await asyncio.sleep(0)


@dataclass
class Harness:
    root: Path
    windows: bool
    clock: FakeClock
    launcher: FakeLauncher
    probe: FakeProbe
    sleep: FakeSleep
    ports: FakePorts
    keys: FakeKeys
    models: FakeModels
    supervisor: EngineSupervisor
    closed: bool = field(default=False)

    @property
    def engines_dir(self) -> Path:
        return self.root / "engines"

    @property
    def run_dir(self) -> Path:
        return self.root / "run"

    @property
    def log_dir(self) -> Path:
        return self.root / "logs"

    def binary(self, engine: EngineName) -> Path:
        kind: Literal["llama", "whisper"] = "llama" if engine == "router" else "whisper"
        return executable(self.engines_dir, kind, windows=self.windows)

    def log_file(self, engine: EngineName) -> Path:
        return self.log_dir / f"{engine}.log"

    def port(self, engine: EngineName) -> int:
        return int(self.supervisor.base_url(engine).rsplit(":", 1)[1])

    def status_of(self, engine: EngineName) -> EngineStatus:
        return next(status for status in self.supervisor.status() if status.engine == engine)

    def state(self, engine: EngineName) -> EngineState:
        return self.status_of(engine).state

    def states(self) -> list[EngineState]:
        return [status.state for status in self.supervisor.status()]

    def message(self, engine: EngineName) -> str:
        message = self.status_of(engine).message
        assert message is not None, f"{engine} has no message"
        return message

    def attempts(self, engine: EngineName) -> list[Attempt]:
        return self.launcher.attempts_of(engine)

    async def start(self) -> None:
        await within(self.supervisor.start())

    async def running(self, *engines: EngineName) -> None:
        await eventually(
            lambda: all(self.state(engine) == "running" for engine in engines),
            f"{', '.join(engines)} running",
        )

    async def relaunched(self, engine: EngineName, launches: int) -> None:
        """Waits until `engine` was launched `launches` times and runs."""
        await eventually(
            lambda: len(self.attempts(engine)) == launches and self.state(engine) == "running",
            f"{engine} launched {launches} times and running",
        )

    async def close(self) -> None:
        """`aclose`, then what must hold after it: nothing left running, nothing pending."""
        if not self.closed:
            self.closed = True
            await within(self.supervisor.aclose())
        assert [p.pid for p in self.launcher.processes if p.alive] == [], "a process outlived it"
        assert self.launcher.overlaps == [], "an engine was launched while it still ran"
        current = asyncio.current_task()
        assert [task for task in asyncio.all_tasks() if task is not current] == []


def _build(root: Path, *, windows: bool = False, recognition_root: Path | None = None) -> Harness:
    clock = FakeClock()
    launcher = FakeLauncher(clock)
    probe = FakeProbe(launcher)
    sleep = FakeSleep(clock, launcher)
    ports = FakePorts()
    keys = FakeKeys()
    models = FakeModels(EVERYTHING)
    for folder in ("engines", "run", "logs"):
        (root / folder).mkdir()
    make = functools.partial(
        EngineSupervisor,
        engines_dir=root / "engines",
        run_dir=root / "run",
        log_dir=root / "logs",
        models=models,
        launcher=launcher,
        probe=probe,
        port=ports,
        new_key=keys,
        clock=clock,
        sleep=sleep,
        windows=windows,
    )
    supervisor = make() if recognition_root is None else make(recognition_root=recognition_root)
    probe.supervisor = supervisor
    return Harness(root, windows, clock, launcher, probe, sleep, ports, keys, models, supervisor)


@pytest.fixture
async def h(tmp_path: Path) -> AsyncIterator[Harness]:
    harness = _build(tmp_path)
    yield harness
    await harness.close()


# ---------------------------------------------------------------- starting


async def test_start_runs_the_router_and_recognition_when_installed(h: Harness) -> None:
    h.launcher.default = {"router": Plan(ready_after=2), "recognition": Plan(ready_after=3)}
    assert h.supervisor.status() == [
        EngineStatus(engine="router", state="stopped"),
        EngineStatus(engine="recognition", state="stopped"),
    ]

    await h.start()
    await h.running("router", "recognition")

    [router] = h.attempts("router")
    assert router.argv == llama_argv(
        h.binary("router"), port=h.port("router"), preset=h.run_dir / "models.ini"
    )
    assert router.env == llama_env(h.supervisor.router_key)  # the key: never in argv
    assert router.log_file == h.log_file("router")
    assert router.preset == router_preset(EVERYTHING.router)  # written before the router read it
    [recognition] = h.attempts("recognition")
    assert recognition.argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=SMALL_EN
    )
    assert "LLAMA_API_KEY" not in (recognition.env or {})
    assert h.supervisor.router_key not in [*recognition.argv, *(recognition.env or {}).values()]
    assert recognition.log_file == h.log_file("recognition")
    # Each was `starting` while its health check had not answered yet, then `running`.
    checks: list[tuple[EngineName, str, int]] = [
        ("router", h.supervisor.base_url("router") + "/health", 2),
        ("recognition", h.supervisor.base_url("recognition") + "/v1/health", 3),
    ]
    for engine, url, ready_after in checks:
        calls = h.probe.calls_of(engine)
        assert {call.url for call in calls} == {url}
        assert [call.state for call in calls[: ready_after + 1]] == ["starting"] * (ready_after + 1)
    assert [call for call in h.probe.calls if call.engine is None] == []
    assert h.supervisor.status() == [
        EngineStatus(engine="router", state="running"),
        EngineStatus(engine="recognition", state="running"),
    ]
    assert (h.run_dir / "models.ini").read_text(encoding="utf-8") == router_preset(
        EVERYTHING.router
    )


async def test_no_recognition_model_means_no_whisper(h: Harness) -> None:
    h.models.current = ROUTER_ONLY

    await h.start()
    await h.running("router")
    await settle()

    assert h.attempts("recognition") == []
    assert h.supervisor.status() == [
        EngineStatus(engine="router", state="running"),
        EngineStatus(engine="recognition", state="stopped"),
    ]


async def test_the_router_starts_before_any_model_is_installed(h: Harness) -> None:
    """The first run: no Kokoro and no chat model yet, but the router runs (spec: router always),
    so the downloads only need `models_changed`."""
    h.models.current = EngineModels(router=(), recognition=None)

    await h.start()
    await h.running("router")

    [router] = h.attempts("router")
    assert router.preset == router_preset(())


async def test_windows_runs_the_exe_files(tmp_path: Path) -> None:
    h = _build(tmp_path, windows=True)
    try:
        await h.start()
        await h.running("router", "recognition")

        assert sorted(attempt.argv[0] for attempt in h.launcher.attempts) == [
            str(h.engines_dir / "llama" / "llama-server.exe"),
            str(h.engines_dir / "whisper" / "whisper-server.exe"),
        ]
    finally:
        await h.close()


# ---------------------------------------------------------------- recognition's working folder
#
# Task 9 ruling: the official whisper-server.exe reads its arguments in the ANSI code page, so
# "José Pérez" in a model path reaches it as "Jos? P?rez" and it exits (0xC0000409). It runs in
# the models folder instead, and only ever gets paths relative to it (Hugging Face cache names:
# ASCII), on start (`-m`) and on `/load`.

SNAPSHOT = Path("models--ggerganov--whisper.cpp") / "snapshots" / "5359861c739e955e79d9a303bcbc"
"""Where a whisper.cpp file sits in the models folder: ASCII, whoever the learner is."""
SMALL_IN_THE_FOLDER = MODELS / SNAPSHOT / "ggml-small.en-q8_0.bin"
BASE_IN_THE_FOLDER = MODELS / SNAPSHOT / "ggml-base.en-q8_0.bin"


def _ascii_arguments(attempt: Attempt) -> bool:
    """Every argument but the binary's own path, which the engine opens by the wide API."""
    return all(argument.isascii() for argument in attempt.argv[1:])


@pytest.fixture
async def rooted(tmp_path: Path) -> AsyncIterator[Harness]:
    """A supervisor whose recognition runs in the models folder."""
    harness = _build(tmp_path, recognition_root=MODELS)
    harness.models.current = EngineModels(router=(KOKORO, CHAT), recognition=SMALL_IN_THE_FOLDER)
    yield harness
    await harness.close()


async def test_recognition_runs_in_the_models_folder_on_a_relative_path(rooted: Harness) -> None:
    h = rooted
    await h.start()
    await h.running("router", "recognition")

    [recognition] = h.attempts("recognition")
    assert recognition.cwd == MODELS
    assert recognition.argv == whisper_argv(
        h.binary("recognition"),
        port=h.port("recognition"),
        model=SMALL_IN_THE_FOLDER.relative_to(MODELS),  # OS-native separators
    )
    assert _ascii_arguments(recognition)
    # The router reads every path itself (it handles UTF-8): as before.
    [router] = h.attempts("router")
    assert router.cwd is None
    assert router.argv == llama_argv(
        h.binary("router"), port=h.port("router"), preset=h.run_dir / "models.ini"
    )


async def test_recognition_keeps_its_working_folder_across_restarts(rooted: Harness) -> None:
    """After a crash, after `models_changed` (another model), and after a given-up engine's
    `ensure`: the same working folder, a relative path each time."""
    h = rooted
    await h.start()
    await h.running("router", "recognition")

    h.launcher.latest("recognition").exit(1)  # a crash
    await h.relaunched("recognition", 2)
    h.models.current = EngineModels(router=(KOKORO, CHAT), recognition=BASE_IN_THE_FOLDER)
    await within(h.supervisor.models_changed())
    await h.relaunched("recognition", 3)
    for launches in range(4, GIVE_UP_FAILURES + 4):
        h.launcher.latest("recognition").exit(1)
        if launches < GIVE_UP_FAILURES + 3:
            await h.relaunched("recognition", launches)
    await eventually(lambda: h.state("recognition") == "failed", "recognition given up")
    await within(h.supervisor.ensure("recognition"))

    attempts = h.attempts("recognition")
    assert {attempt.cwd for attempt in attempts} == {MODELS}
    assert all(_ascii_arguments(attempt) for attempt in attempts)
    model = attempts[0].argv.index("-m") + 1
    assert [attempt.argv[model] for attempt in attempts] == [
        str(SNAPSHOT / "ggml-small.en-q8_0.bin"),
        str(SNAPSHOT / "ggml-small.en-q8_0.bin"),
        *[str(SNAPSHOT / "ggml-base.en-q8_0.bin")] * (len(attempts) - 2),
    ]


async def test_a_recognition_model_outside_the_folder_keeps_its_absolute_path(
    rooted: Harness,
) -> None:
    """A file the models folder does not hold (a configured one, elsewhere): it cannot be named
    relative to the folder, so it is named as before, and whisper runs where the api runs."""
    h = rooted
    elsewhere = Path("/opt/whisper models/ggml-small.en-q8_0.bin")
    h.models.current = EngineModels(router=(KOKORO,), recognition=elsewhere)

    await h.start()
    await h.running("router", "recognition")

    [recognition] = h.attempts("recognition")
    assert recognition.cwd is None
    assert recognition.argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=elsewhere
    )


async def test_without_a_recognition_root_recognition_runs_as_before(h: Harness) -> None:
    """Docker never runs engines; a supervisor built without the root keeps absolute paths."""
    await h.start()
    await h.running("router", "recognition")

    [recognition] = h.attempts("recognition")
    assert recognition.cwd is None
    assert recognition.argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=SMALL_EN
    )


async def test_ports_and_key_are_fixed_for_the_api_life(h: Harness) -> None:
    # Chosen once, when the supervisor is made, before anything starts: one port per engine.
    assert len(h.ports.given) == 2
    assert h.keys.given == [h.supervisor.router_key]
    urls = {engine: h.supervisor.base_url(engine) for engine in ENGINES}
    assert sorted(urls.values()) == [f"http://127.0.0.1:{port}" for port in h.ports.given]

    await h.start()
    await h.running("router", "recognition")
    h.launcher.latest("router").exit(1)
    h.launcher.latest("recognition").exit(1)
    await h.relaunched("router", 2)
    await h.relaunched("recognition", 2)
    h.models.current = replace(EVERYTHING, router=(KOKORO,))
    await within(h.supervisor.models_changed())
    await h.relaunched("router", 3)

    assert {engine: h.supervisor.base_url(engine) for engine in ENGINES} == urls
    assert h.supervisor.router_key == h.keys.given[0]
    assert (len(h.ports.given), len(h.keys.given)) == (2, 1)
    router = llama_argv(h.binary("router"), port=h.port("router"), preset=h.run_dir / "models.ini")
    assert [(attempt.argv, attempt.env) for attempt in h.attempts("router")] == [
        (router, llama_env(h.keys.given[0]))
    ] * 3
    recognition = whisper_argv(h.binary("recognition"), port=h.port("recognition"), model=SMALL_EN)
    assert [attempt.argv for attempt in h.attempts("recognition")] == [recognition] * 2


# ---------------------------------------------------------------- crashes and backoff


async def test_a_crash_restarts_with_backoff(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    # The next two launches die before their health check answers; the third one runs.
    h.launcher.plans["router"] = [Plan(exits_at_once=1), Plan(exits_at_once=1)]

    h.launcher.latest("router").exit(1)  # the running router crashes
    await h.relaunched("router", 4)

    assert h.sleep.before_each_launch("router") == [1, 2, 4]
    gaps = [b.at - a.at for a, b in pairwise(h.attempts("router"))]
    assert [gap >= backoff_s(n) - EPS for n, gap in enumerate(gaps, start=1)] == [True] * 3


async def test_the_backoff_starts_over_after_a_healthy_start(h: Harness) -> None:
    """The backoff counts the failures since the last healthy start."""
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    h.launcher.latest("router").exit(1)
    await h.relaunched("router", 2)
    h.launcher.latest("router").exit(1)
    await h.relaunched("router", 3)

    assert h.sleep.before_each_launch("router") == [1, 1]


async def test_five_failures_in_ten_minutes_give_up(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    for launches in range(2, GIVE_UP_FAILURES + 1):
        h.launcher.latest("router").exit(1)
        await h.relaunched("router", launches)
    h.launcher.latest("router").exit(1)  # the fifth failure, within a minute
    await eventually(lambda: h.state("router") == "failed", "router failed")
    await settle()

    assert len(h.attempts("router")) == GIVE_UP_FAILURES  # no sixth start
    assert h.state("router") == "failed"
    message = h.message("router")
    assert str(h.binary("router")) in message
    assert str(h.log_file("router")) in message

    await within(h.supervisor.ensure("router"))  # the next request that needs it tries again

    assert len(h.attempts("router")) == GIVE_UP_FAILURES + 1
    assert h.status_of("router") == EngineStatus(engine="router", state="running")


async def test_failures_spread_over_more_than_ten_minutes_keep_restarting(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    for launches in range(2, GIVE_UP_FAILURES + 3):  # six crashes, 200 s apart
        h.clock.now += 200  # it ran quietly for a while
        h.launcher.latest("router").exit(1)
        await h.relaunched("router", launches)

    assert h.state("router") == "running"


async def test_an_engine_that_dies_before_answering_is_not_waited_for(h: Harness) -> None:
    """Review Focus 2: a binary that starts but cannot run (a missing `libgomp`: the loader
    exits with 127) ends its start at once, not after START_TIMEOUT_S; the engine gives up after
    the backoff, with a message that has the exit code, the binary and the log file."""
    h.launcher.default["recognition"] = Plan(exits_at_once=127)

    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    attempts = h.attempts("recognition")
    assert len(attempts) == GIVE_UP_FAILURES
    gaps = [b.at - a.at for a, b in pairwise(attempts)]
    assert [
        backoff_s(n) - EPS <= gap <= backoff_s(n) + 5 for n, gap in enumerate(gaps, start=1)
    ] == [True] * (GIVE_UP_FAILURES - 1), gaps
    message = h.message("recognition")
    assert "127" in message
    assert str(h.binary("recognition")) in message
    assert str(h.log_file("recognition")) in message
    assert h.state("router") == "running"  # the other engine runs on


def _could_not_start(h: Harness, engine: EngineName, error: OSError) -> set[str]:
    """The message for a binary that cannot start, with the error as `str()` or as its text."""
    return {
        f"{engine} could not start ({h.binary(engine)}): {text}. See {h.log_file(engine)}."
        for text in (str(error), error.strerror)
    }


@pytest.mark.parametrize(
    "error",
    [
        EXEC_FORMAT,  # a binary for another system, or a damaged download
        FileNotFoundError(2, "No such file or directory"),  # quarantined by an antivirus
        PermissionError(13, "Permission denied"),  # a lost exec bit
    ],
    ids=["exec format", "missing", "not executable"],
)
async def test_binary_that_cannot_start_fails_with_its_path_and_log(
    h: Harness, error: OSError
) -> None:
    """Review Focus 2: `failed` with a message that names the binary and the log file, after
    the backoff, never in a tight loop; and `start` still returns, so the api comes up and can
    report it."""
    h.launcher.default["recognition"] = error

    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    attempts = h.attempts("recognition")
    assert len(attempts) == GIVE_UP_FAILURES
    gaps = [b.at - a.at for a, b in pairwise(attempts)]
    assert [gap >= backoff_s(n) - EPS for n, gap in enumerate(gaps, start=1)] == [True] * (
        GIVE_UP_FAILURES - 1
    ), gaps
    assert h.message("recognition") in _could_not_start(h, "recognition", error)
    assert h.state("router") == "running"


async def test_a_binary_that_cannot_start_is_retried_after_1_2_4_and_8_seconds(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    h.launcher.default["recognition"] = EXEC_FORMAT
    h.models.current = EngineModels(router=(KOKORO,), recognition=SMALL_EN)

    await within(h.supervisor.models_changed())  # recognition was downloaded
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")

    assert h.sleep.before_each_launch("recognition") == [1, 2, 4, 8]


async def test_a_router_that_cannot_start_fails_with_its_path_and_log(h: Harness) -> None:
    h.launcher.default["router"] = EXEC_FORMAT

    await h.start()
    await eventually(lambda: h.state("router") == "failed", "router failed")
    await h.running("recognition")
    await settle()

    assert len(h.attempts("router")) == GIVE_UP_FAILURES
    assert h.message("router") in _could_not_start(h, "router", EXEC_FORMAT)


async def test_health_timeout_counts_as_a_failure(h: Harness) -> None:
    h.launcher.plans["recognition"] = [Plan(ready_after=None)]  # never answers; the next one does

    await h.start()
    await h.relaunched("recognition", 2)

    first, _ = h.launcher.launched("recognition")
    started, restarted = h.attempts("recognition")
    stopped_at = first.terminated_at if first.terminated_at is not None else first.killed_at
    assert stopped_at is not None, "the process that never answered was not stopped"
    assert START_TIMEOUT_S - EPS <= stopped_at - started.at <= START_TIMEOUT_S + 5
    assert not first.alive
    assert restarted.at - stopped_at >= backoff_s(1) - EPS  # a failure: the backoff applies


async def test_a_model_path_the_preset_cannot_hold_fails_the_router(h: Harness) -> None:
    """The preset cannot quote a `;` (Task 1 ruling): the router is `failed` with the preset's
    own message, without a launch and without retrying; the api still starts."""
    bad = RouterModel(alias="chat-medium", model=Path("/home/a;b/models/gemma-3-4b-it.gguf"))
    with pytest.raises(PresetPathError) as refused:
        router_preset((KOKORO, bad))
    h.models.current = EngineModels(router=(KOKORO, bad), recognition=SMALL_EN)

    await h.start()
    await eventually(lambda: h.state("router") == "failed", "router failed")
    await h.running("recognition")
    await settle()

    assert h.attempts("router") == []
    assert h.status_of("router") == EngineStatus(
        engine="router", state="failed", message=str(refused.value)
    )
    assert h.models.calls <= 2  # not read again and again
    with pytest.raises(EngineUnavailable) as raised:
        await within(h.supervisor.ensure("router"))
    assert str(refused.value) in raised.value.message
    assert h.attempts("router") == []

    h.models.current = EVERYTHING  # the learner moved the data folder
    await within(h.supervisor.models_changed())
    await h.running("router")

    [router] = h.attempts("router")
    assert router.preset == router_preset(EVERYTHING.router)


# ---------------------------------------------------------------- models change


async def test_models_changed_rewrites_the_preset_and_restarts_the_router_only_when_it_changed(
    h: Harness,
) -> None:
    preset = h.run_dir / "models.ini"
    h.models.current = EngineModels(router=(KOKORO,), recognition=SMALL_EN)
    await h.start()
    await h.running("router", "recognition")
    router, recognition = h.launcher.latest("router"), h.launcher.latest("recognition")
    calls = h.models.calls

    await within(h.supervisor.models_changed())  # nothing new
    await settle()

    assert h.models.calls == calls + 1  # it read them again
    assert preset.read_text(encoding="utf-8") == router_preset((KOKORO,))
    assert (len(h.attempts("router")), len(h.attempts("recognition"))) == (1, 1)
    assert (router.terminated_at, recognition.terminated_at) == (None, None)

    h.models.current = EngineModels(router=(KOKORO, CHAT), recognition=SMALL_EN)  # a chat model
    await within(h.supervisor.models_changed())
    await h.relaunched("router", 2)

    assert preset.read_text(encoding="utf-8") == router_preset((KOKORO, CHAT))
    first, second = h.attempts("router")
    assert second.preset == router_preset((KOKORO, CHAT))  # rewritten before the new router
    assert (second.argv, second.env) == (first.argv, first.env)
    assert router.terminated_at is not None
    assert not router.alive
    assert len(h.attempts("recognition")) == 1  # recognition untouched
    assert recognition.alive


async def test_models_changed_starts_recognition_after_a_download(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    h.models.current = EngineModels(router=(KOKORO,), recognition=SMALL_EN)
    await within(h.supervisor.models_changed())
    await h.running("recognition")

    [recognition] = h.attempts("recognition")
    assert recognition.argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=SMALL_EN
    )
    assert recognition.log_file == h.log_file("recognition")
    assert len(h.attempts("router")) == 1  # the same preset: the router keeps running


async def test_models_changed_restarts_recognition_on_another_model(h: Harness) -> None:
    await h.start()
    await h.running("router", "recognition")
    old = h.launcher.latest("recognition")

    h.models.current = replace(EVERYTHING, recognition=BASE_EN)
    await within(h.supervisor.models_changed())
    await h.relaunched("recognition", 2)

    assert h.attempts("recognition")[1].argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=BASE_EN
    )
    assert old.terminated_at is not None
    assert not old.alive
    assert len(h.attempts("router")) == 1


async def test_models_changed_stops_recognition_when_its_model_is_removed(h: Harness) -> None:
    await h.start()
    await h.running("router", "recognition")
    old = h.launcher.latest("recognition")

    h.models.current = replace(EVERYTHING, recognition=None)
    await within(h.supervisor.models_changed())
    await eventually(lambda: h.state("recognition") == "stopped", "recognition stopped")
    await settle()

    assert not old.alive
    assert len(h.attempts("recognition")) == 1  # a stop is not a crash: no restart
    assert h.status_of("recognition") == EngineStatus(engine="recognition", state="stopped")


async def test_restarts_for_new_models_are_not_failures(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    for launches in range(2, GIVE_UP_FAILURES + 3):  # six model changes in a minute
        chats = (CHAT,) if launches % 2 == 0 else ()
        h.models.current = EngineModels(router=(KOKORO, *chats), recognition=None)
        await within(h.supervisor.models_changed())
        await h.relaunched("router", launches)

    await settle()
    assert len(h.attempts("router")) == GIVE_UP_FAILURES + 2
    assert h.status_of("router") == EngineStatus(engine="router", state="running")


async def test_a_router_restart_kills_an_old_router_that_ignores_terminate(h: Harness) -> None:
    """Never two routers on one port: the old one is gone before the new one launches."""
    h.models.current = ROUTER_ONLY
    h.launcher.plans["router"] = [Plan(ignores_terminate=True)]
    await h.start()
    await h.running("router")
    old = h.launcher.latest("router")

    h.models.current = replace(ROUTER_ONLY, router=(KOKORO, CHAT))
    await within(h.supervisor.models_changed())
    await h.relaunched("router", 2)

    assert old.terminated_at is not None
    assert old.killed_at is not None
    assert old.terminated_at <= old.killed_at <= h.attempts("router")[1].at
    assert not old.alive


# ---------------------------------------------------------------- ensure


async def test_ensure_retries_a_given_up_engine_once(h: Harness) -> None:
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES + [Plan(ready_after=2)]
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()
    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES

    await within(h.supervisor.ensure("recognition"))

    # It returns once the engine answers its health check, and the failure is forgotten.
    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES + 1
    assert h.status_of("recognition") == EngineStatus(engine="recognition", state="running")


async def test_ensure_gives_a_given_up_engine_only_one_more_try(h: Harness) -> None:
    h.launcher.default["recognition"] = EXEC_FORMAT
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    with pytest.raises(EngineUnavailable) as raised:
        await within(h.supervisor.ensure("recognition"))
    await settle()

    assert raised.value.reason == "unavailable"
    assert "recognition" in raised.value.message.lower()
    assert "Exec format error" in raised.value.message
    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES + 1  # not a new round of backoff
    assert h.state("recognition") == "failed"


async def test_ensure_raises_engine_unavailable(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    with pytest.raises(EngineUnavailable) as raised:
        await within(h.supervisor.ensure("recognition"))  # no recognition model installed

    assert isinstance(raised.value, ProviderError)
    assert raised.value.reason == "unavailable"
    assert "recognition" in raised.value.message.lower()
    assert h.attempts("recognition") == []
    await within(h.supervisor.ensure("router"))  # a running engine is simply there
    assert len(h.attempts("router")) == 1


async def test_ensure_waits_for_an_engine_that_is_starting(h: Harness) -> None:
    h.launcher.default["recognition"] = Plan(ready_after=20)
    starting = asyncio.create_task(h.supervisor.start())
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 3, "recognition probed")

    await within(h.supervisor.ensure("recognition"))

    assert h.state("recognition") == "running"
    assert len(h.attempts("recognition")) == 1  # the start in progress, not a second one
    await within(starting)


async def test_concurrent_ensures_start_a_given_up_engine_once(h: Harness) -> None:
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES + [Plan(ready_after=3)]
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    await within(
        asyncio.gather(h.supervisor.ensure("recognition"), h.supervisor.ensure("recognition"))
    )

    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES + 1
    assert h.state("recognition") == "running"


def test_engine_unavailable_is_a_provider_error() -> None:
    error = EngineUnavailable("recognition", "No speech recognition model is installed.")

    assert isinstance(error, ProviderError)
    assert error.reason == "unavailable"
    assert "No speech recognition model is installed." in error.message
    assert str(error) == error.message


def test_the_contract_names_the_engines_and_states_of_the_domain() -> None:
    def literal(annotation: Any) -> set[object]:
        return set(get_args(getattr(annotation, "__value__", annotation)))

    fields = EngineStatus.model_fields
    assert literal(fields["engine"].annotation) == literal(EngineName) == set(ENGINES)
    assert literal(fields["state"].annotation) == literal(EngineState)


# ---------------------------------------------------------------- aclose


async def test_aclose_terminates_then_kills(h: Harness) -> None:
    h.launcher.plans["recognition"] = [Plan(ignores_terminate=True)]
    await h.start()
    await h.running("router", "recognition")
    router, recognition = h.launcher.latest("router"), h.launcher.latest("recognition")

    await h.close()  # nothing left running, nothing pending
    await settle()

    assert router.terminated_at is not None
    assert router.killed_at is None  # it stopped when asked
    assert recognition.terminated_at is not None
    assert recognition.killed_at is not None
    assert 5 - EPS <= recognition.killed_at - recognition.terminated_at <= 6
    assert (len(h.attempts("router")), len(h.attempts("recognition"))) == (1, 1)  # no restart
    assert h.states() == ["stopped", "stopped"]


async def test_aclose_does_not_wait_when_every_process_stops(h: Harness) -> None:
    await h.start()
    await h.running("router", "recognition")
    closing_at = h.clock()

    await h.close()

    assert h.clock() - closing_at < 5
    assert [process.killed_at for process in h.launcher.processes] == [None, None]


async def test_aclose_cancels_a_pending_restart(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    h.sleep.hold_next = True  # the backoff after the crash waits until cancelled

    h.launcher.latest("router").exit(1)
    await eventually(lambda: h.sleep.holding is not None, "the backoff began")
    await h.close()
    await settle()

    assert h.sleep.cancelled == [backoff_s(1)]
    assert len(h.attempts("router")) == 1  # no restart afterwards


async def test_aclose_during_a_start_leaves_nothing_running(h: Harness) -> None:
    h.launcher.default["recognition"] = Plan(ready_after=None)  # it never answers
    starting = asyncio.create_task(h.supervisor.start())
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 3, "recognition probed")

    h.closed = True
    await within(h.supervisor.aclose())
    await eventually(starting.done, "start ended")
    with contextlib.suppress(asyncio.CancelledError):
        await starting  # ends quietly, or cancelled
    await settle()

    assert (len(h.attempts("router")), len(h.attempts("recognition"))) == (1, 1)
    assert h.states() == ["stopped", "stopped"]
    await h.close()  # nothing left running, nothing pending


# ---------------------------------------------------------------- audit: Review Focus 2


async def test_an_engine_that_never_answers_gives_up_with_its_binary_and_log(h: Harness) -> None:
    """A binary that runs but never serves (a GPU driver that hangs): five health timeouts give
    it up, each process stopped before the next, with the binary and the log in the message."""
    h.launcher.default["recognition"] = Plan(ready_after=None)

    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES
    assert [p.alive for p in h.launcher.launched("recognition")] == [False] * GIVE_UP_FAILURES
    message = h.message("recognition")
    assert str(h.binary("recognition")) in message
    assert str(h.log_file("recognition")) in message


async def test_every_request_for_a_broken_engine_tries_once_never_in_a_loop(h: Harness) -> None:
    """After the give-up, each request that needs the engine costs one start, and gets the
    message that names the binary and the log."""
    h.launcher.default["recognition"] = EXEC_FORMAT
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()

    for request in range(1, 4):
        with pytest.raises(EngineUnavailable) as raised:
            await within(h.supervisor.ensure("recognition"))
        assert raised.value.message in _could_not_start(h, "recognition", EXEC_FORMAT)
        assert len(h.attempts("recognition")) == GIVE_UP_FAILURES + request
    await settle()

    assert len(h.attempts("recognition")) == GIVE_UP_FAILURES + 3
    assert h.message("recognition") in _could_not_start(h, "recognition", EXEC_FORMAT)


# ---------------------------------------------------------------- audit: ensure


async def test_ensure_cuts_a_backoff_short(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    h.sleep.hold_next = True  # the backoff after the crash would wait until cancelled
    h.launcher.latest("router").exit(1)
    await eventually(lambda: h.sleep.holding is not None, "the backoff began")

    await within(h.supervisor.ensure("router"))

    assert h.status_of("router") == EngineStatus(engine="router", state="running")
    assert len(h.attempts("router")) == 2
    assert h.sleep.cancelled == [backoff_s(1)]


async def test_ensure_during_a_backoff_raises_the_error_of_the_attempt_it_woke(
    h: Harness,
) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    h.launcher.plans["router"] = [EXEC_FORMAT]  # the attempt ensure wakes cannot start
    h.sleep.hold_next = True
    h.launcher.latest("router").exit(1)
    await eventually(lambda: h.sleep.holding is not None, "the backoff began")

    with pytest.raises(EngineUnavailable) as raised:
        await within(h.supervisor.ensure("router"))

    assert raised.value.message in _could_not_start(h, "router", EXEC_FORMAT)
    assert len(h.attempts("router")) == 2  # the attempt it woke, only
    await h.relaunched("router", 3)  # the backoff goes on, and the next launch runs
    assert h.sleep.before_each_launch("router")[-1] == backoff_s(2)


async def test_a_cancelled_ensure_leaves_no_engine_behind(h: Harness) -> None:
    """The request that asked for the engine goes away (the learner closed the conversation)
    while the one more try waits for health. The engine must not be left half-started: no
    process nobody watches, no second one on the same port when the next request asks."""
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES + [Plan(ready_after=50)]
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()
    ensuring = asyncio.create_task(h.supervisor.ensure("recognition"))
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 2, "the try waits")

    ensuring.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await ensuring
    await settle()
    await within(h.supervisor.ensure("recognition"))  # the next request

    assert h.state("recognition") == "running"
    assert [p.alive for p in h.launcher.launched("recognition")].count(True) == 1
    assert h.launcher.overlaps == []


async def test_ensure_during_a_model_change_waits_for_the_new_engine(h: Harness) -> None:
    """While a new recognition model replaces the old one, the engine is not `running`: a
    request then waits for the new process instead of using the one on its way out."""
    h.launcher.plans["recognition"] = [Plan(ignores_terminate=True)]  # its stop takes 5 s
    await h.start()
    await h.running("router", "recognition")
    old = h.launcher.latest("recognition")
    h.models.current = replace(EVERYTHING, recognition=BASE_EN)
    changing = asyncio.create_task(h.supervisor.models_changed())
    await eventually(lambda: old.terminated_at is not None, "the old recognition asked to stop")

    assert h.state("recognition") != "running"
    await within(h.supervisor.ensure("recognition"))

    new = h.launcher.latest("recognition")
    assert new is not old
    assert new.alive
    assert h.state("recognition") == "running"
    await within(changing)


async def test_an_ensure_waiting_for_a_start_survives_a_model_change(h: Harness) -> None:
    """A request waits for recognition to start; meanwhile the learner picks another model. The
    request gets the new engine, not an error."""
    h.launcher.plans["recognition"] = [Plan(ready_after=None)]  # the first one never answers
    await h.start()
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 2, "recognition starting")
    ensuring = asyncio.create_task(h.supervisor.ensure("recognition"))
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 4, "the request waits")

    h.models.current = replace(EVERYTHING, recognition=BASE_EN)
    await within(h.supervisor.models_changed())
    await within(ensuring)

    assert h.state("recognition") == "running"
    assert h.attempts("recognition")[-1].argv == whisper_argv(
        h.binary("recognition"), port=h.port("recognition"), model=BASE_EN
    )


# ---------------------------------------------------------------- audit: models change


async def test_a_running_router_stops_when_a_new_model_path_cannot_be_written(
    h: Harness,
) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    old = h.launcher.latest("router")
    bad = RouterModel(alias="chat-medium", model=Path("/home/a;b/models/gemma-3-4b-it.gguf"))
    with pytest.raises(PresetPathError) as refused:
        router_preset((KOKORO, bad))
    h.models.current = EngineModels(router=(KOKORO, bad), recognition=None)

    await within(h.supervisor.models_changed())
    await settle()

    assert h.status_of("router") == EngineStatus(
        engine="router", state="failed", message=str(refused.value)
    )
    assert not old.alive
    assert len(h.attempts("router")) == 1

    h.models.current = ROUTER_ONLY  # the model is removed: the preset the router had before
    await within(h.supervisor.models_changed())
    await h.relaunched("router", 2)

    assert h.attempts("router")[1].preset == router_preset((KOKORO,))


# ---------------------------------------------------------------- audit: aclose in every phase
# Anti-goal: "A process outlives the app". Whatever the supervisor is doing when the api ends,
# aclose leaves no process and no task, and nothing is launched after it.


def _quiet(end: BaseException | None) -> bool:
    """How a call caught by aclose may end: it returns, is cancelled, or says the engine is
    unavailable."""
    return end is None or isinstance(end, asyncio.CancelledError | EngineUnavailable)


async def close_meanwhile(
    h: Harness, *calls: asyncio.Task[None], then: Callable[[], object] = lambda: None
) -> list[BaseException | None]:
    """`aclose` while `calls` are half-way, then `then()`, then let the calls end. Returns how
    each ended (None: it returned) after checking that aclose left nothing behind."""
    begun = len(h.launcher.attempts)
    h.closed = True
    await within(h.supervisor.aclose())
    then()
    ends: list[BaseException | None] = []
    for call in calls:
        await eventually(call.done, "the call in progress ended")
        ends.append(asyncio.CancelledError() if call.cancelled() else call.exception())
    await settle()
    assert h.launcher.attempts[begun:] == [], "an engine was launched after aclose"
    await h.close()  # nothing left running, nothing pending
    return ends


async def test_nothing_starts_after_aclose(h: Harness) -> None:
    await h.start()
    await h.running("router", "recognition")
    await h.close()

    await within(h.supervisor.start())
    h.models.current = EngineModels(router=(KOKORO,), recognition=BASE_EN)
    await within(h.supervisor.models_changed())
    with pytest.raises(EngineUnavailable) as raised:
        await within(h.supervisor.ensure("router"))
    await settle()

    assert raised.value.reason == "unavailable"
    assert (len(h.attempts("router")), len(h.attempts("recognition"))) == (1, 1)
    assert h.states() == ["stopped", "stopped"]
    await h.close()


async def test_aclose_while_start_reads_the_models(h: Harness) -> None:
    gate = h.models.gate = asyncio.Event()
    starting = asyncio.create_task(h.supervisor.start())
    await eventually(lambda: h.models.calls == 1, "start reads the models")

    [end] = await close_meanwhile(h, starting, then=gate.set)

    assert _quiet(end), end
    assert h.launcher.attempts == []


async def test_aclose_while_the_engines_are_being_launched(h: Harness) -> None:
    gate = h.launcher.gate = asyncio.Event()
    starting = asyncio.create_task(h.supervisor.start())
    await eventually(lambda: len(h.launcher.attempts) == 2, "both launches begun")

    [end] = await close_meanwhile(h, starting, then=gate.set)

    assert _quiet(end), end


async def test_aclose_right_after_a_crash_restarts_nothing(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")

    h.launcher.latest("router").exit(1)
    await h.close()  # at once: before the supervisor saw the exit
    await settle()

    assert len(h.attempts("router")) == 1
    assert h.states() == ["stopped", "stopped"]


async def test_aclose_while_ensure_launches_an_engine(h: Harness) -> None:
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()
    gate = h.launcher.gate = asyncio.Event()  # the one more try's process is slow to appear
    ensuring = asyncio.create_task(h.supervisor.ensure("recognition"))
    await eventually(
        lambda: len(h.attempts("recognition")) == GIVE_UP_FAILURES + 1, "the one more try began"
    )

    [end] = await close_meanwhile(h, ensuring, then=gate.set)

    assert isinstance(end, EngineUnavailable), end


async def test_aclose_while_ensure_waits_for_health(h: Harness) -> None:
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES + [Plan(ready_after=None)]
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()
    ensuring = asyncio.create_task(h.supervisor.ensure("recognition"))
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 2, "the try waits")

    [end] = await close_meanwhile(h, ensuring)

    assert isinstance(end, EngineUnavailable), end


async def test_aclose_while_ensure_waits_for_a_restart(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    await h.start()
    await h.running("router")
    h.launcher.plans["router"] = [Plan(ready_after=None)]  # the restart never answers
    h.launcher.latest("router").exit(1)
    await eventually(lambda: len(h.attempts("router")) == 2, "the restart began")
    probed = len(h.probe.calls_of("router"))
    ensuring = asyncio.create_task(h.supervisor.ensure("router"))
    await eventually(lambda: len(h.probe.calls_of("router")) >= probed + 2, "the request waits")

    [end] = await close_meanwhile(h, ensuring)

    assert isinstance(end, EngineUnavailable), end


async def test_aclose_while_models_changed_restarts_the_router(h: Harness) -> None:
    h.models.current = ROUTER_ONLY
    h.launcher.plans["router"] = [Plan(ignores_terminate=True)]  # its stop takes the 5 s grace
    await h.start()
    await h.running("router")
    old = h.launcher.latest("router")
    h.models.current = replace(ROUTER_ONLY, router=(KOKORO, CHAT))
    changing = asyncio.create_task(h.supervisor.models_changed())
    await eventually(lambda: old.terminated_at is not None, "the old router asked to stop")

    [end] = await close_meanwhile(h, changing)

    assert _quiet(end), end


async def test_aclose_while_models_changed_restarts_recognition(h: Harness) -> None:
    h.launcher.plans["recognition"] = [Plan(ignores_terminate=True)]
    await h.start()
    await h.running("router", "recognition")
    old = h.launcher.latest("recognition")
    h.models.current = replace(EVERYTHING, recognition=BASE_EN)
    changing = asyncio.create_task(h.supervisor.models_changed())
    await eventually(lambda: old.terminated_at is not None, "the old recognition asked to stop")

    [end] = await close_meanwhile(h, changing)

    assert _quiet(end), end


async def _a_request_waits_for_health(h: Harness) -> asyncio.Task[None]:
    """Recognition given up, then a request's one more try that never answers its health
    check: the request holds the engine while it waits."""
    h.launcher.plans["recognition"] = [EXEC_FORMAT] * GIVE_UP_FAILURES + [Plan(ready_after=None)]
    await h.start()
    await eventually(lambda: h.state("recognition") == "failed", "recognition failed")
    await settle()
    ensuring = asyncio.create_task(h.supervisor.ensure("recognition"))
    await eventually(lambda: len(h.probe.calls_of("recognition")) >= 2, "the try waits")
    return ensuring


async def test_aclose_while_models_changed_waits_for_a_request(h: Harness) -> None:
    ensuring = await _a_request_waits_for_health(h)
    h.models.current = replace(EVERYTHING, recognition=BASE_EN)
    changing = asyncio.create_task(h.supervisor.models_changed())
    await settle()  # it waits for the request to let go of recognition

    ends = await close_meanwhile(h, ensuring, changing)

    assert isinstance(ends[0], EngineUnavailable), ends
    assert _quiet(ends[1]), ends


async def test_aclose_while_requests_queue_for_an_engine(h: Harness) -> None:
    ensuring = await _a_request_waits_for_health(h)
    queued = asyncio.create_task(h.supervisor.ensure("recognition"))
    await settle()  # the second request waits behind the first

    ends = await close_meanwhile(h, ensuring, queued)

    assert [isinstance(end, EngineUnavailable) for end in ends] == [True, True], ends
