"""The entry point: a uvicorn server configured from `Settings`. In local mode it also stops when
its stdin closes (spec: "The process tree"): Tauri closes it to ask for a graceful exit. Should
that graceful exit hang, a timer then forces it (final review): the app's own kill may have died
with the app."""

import inspect
import io
import os
import sys
import threading
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import pytest
import uvicorn
from pydantic import ValidationError
from uvicorn.config import LOGGING_CONFIG

from vt_api import __main__ as entrypoint
from vt_api import lifeline
from vt_api.logs import log_config
from vt_api.realtime.session import CLOSE_GRACE_S

CONFIG = inspect.signature(uvicorn.Config)
"""The real `uvicorn.Config(...)` parameters: arguments are compared by name, however passed."""
APP_EXIT_S = 15.0
"""How long the desktop app waits after closing the api's stdin before it kills the process tree
(plan, Global Constraints, "Lifecycle numbers"). The Rust side holds it: no Python constant."""
NOTE_SAVE_S = 1.0
"""Room, after the session's close grace, to write the note before uvicorn gives up (uvicorn
starts its own clock only 0.1 s after the session's)."""
LIFESPAN_S = 2.0
"""The lifespan's shutdown, after the connections: the note-taker, the engines (terminated) and
the database. 0.5 s with the real engines in the Task 9 suite."""


class FakeServer:
    """`uvicorn.Server`: `run()` stands for the serving loop, which runs until `should_exit`."""

    def __init__(self, config: object, during_run: Callable[[FakeServer], None]) -> None:
        self.config = config
        self.should_exit = False
        self.force_exit = False
        """uvicorn's second Ctrl+C: skips waiting for connections and the lifespan's end."""
        self.runs = 0
        self._during_run = during_run

    def run(self, sockets: object = None) -> None:
        self.runs += 1
        self._during_run(self)


@dataclass
class FakeUvicorn:
    configs: list[dict[str, Any]] = field(default_factory=list)
    """Each `uvicorn.Config(...)`'s arguments by name, defaults included."""
    servers: list[FakeServer] = field(default_factory=list)
    during_run: Callable[[FakeServer], None] = lambda server: None

    def config(self, *args: Any, **kwargs: Any) -> object:
        bound = CONFIG.bind(*args, **kwargs)
        bound.apply_defaults()
        self.configs.append(dict(bound.arguments))
        return object()

    def server(self, config: object) -> FakeServer:
        server = FakeServer(config, self.during_run)
        self.servers.append(server)
        return server


class ForcedExits:
    """`force_exit_after` in the entry point: records each call, and starts nothing. A real one
    would end the test run with `os._exit(1)` twenty seconds after a test closed stdin."""

    def __init__(self) -> None:
        self.seconds: list[float] = []
        self.started = threading.Event()

    def __call__(self, seconds: float, exit: Callable[[int], object] = os._exit) -> threading.Timer:
        self.seconds.append(seconds)
        self.started.set()
        return threading.Timer(seconds, lambda: None)  # never started


@pytest.fixture(autouse=True)
def forced_exits(monkeypatch: pytest.MonkeyPatch) -> Iterator[ForcedExits]:
    """Every test here: the forced exit recorded, never armed, whether `main()` reaches it as
    `lifeline.force_exit_after` or as a name of its own. A timer started anyway is cancelled."""
    forced = ForcedExits()
    monkeypatch.setattr(lifeline, "force_exit_after", forced, raising=False)
    monkeypatch.setattr(entrypoint, "force_exit_after", forced, raising=False)
    before = set(threading.enumerate())
    yield forced
    for thread in set(threading.enumerate()) - before:
        if isinstance(thread, threading.Timer):
            thread.cancel()


def _no_uvicorn_run(*args: Any, **kwargs: Any) -> None:
    raise AssertionError("main() runs a uvicorn.Server, not uvicorn.run (no stdin lifeline)")


@pytest.fixture
def fake_uvicorn(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> FakeUvicorn:
    fake = FakeUvicorn()
    monkeypatch.setattr(uvicorn, "Config", fake.config)
    monkeypatch.setattr(uvicorn, "Server", fake.server)
    monkeypatch.setattr(uvicorn, "run", _no_uvicorn_run)
    # `main()` reads `.env` from the working folder: not the developer's.
    monkeypatch.chdir(tmp_path)
    return fake


class Stdin:
    """A pipe as the api's stdin; the write end is the parent's (Tauri's)."""

    def __init__(self) -> None:
        read_fd, self._write_fd = os.pipe()
        self.wrapper = io.TextIOWrapper(os.fdopen(read_fd, "rb"))
        self._writing = True

    def close_write(self) -> None:
        if self._writing:
            self._writing = False
            os.close(self._write_fd)

    def close(self) -> None:
        self.close_write()  # first, so a watcher blocked on read ends
        self.wrapper.close()


@pytest.fixture
def stdin(monkeypatch: pytest.MonkeyPatch) -> Iterator[Stdin]:
    stdin = Stdin()
    monkeypatch.setattr(sys, "stdin", stdin.wrapper)
    yield stdin
    stdin.close()


def _wait_for(condition: Callable[[], bool], timeout_s: float) -> bool:
    deadline = time.monotonic() + timeout_s
    while not condition():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


@dataclass
class Run:
    """What happened while the server ran, the parent closing the api's stdin meanwhile."""

    new_threads: set[threading.Thread] = field(default_factory=set)
    stopping_before_eof: bool | None = None
    stopping_after_eof: bool | None = None


def _run_and_close_stdin(fake: FakeUvicorn, stdin: Stdin, wait_s: float) -> Run:
    before = set(threading.enumerate())
    run = Run()

    def during_run(server: FakeServer) -> None:
        run.new_threads = set(threading.enumerate()) - before
        run.stopping_before_eof = server.should_exit
        stdin.close_write()
        run.stopping_after_eof = _wait_for(lambda: server.should_exit, wait_s)

    fake.during_run = during_run
    entrypoint.main()
    [server] = fake.servers
    assert server.runs == 1
    return run


def test_runs_uvicorn_with_the_settings(
    monkeypatch: pytest.MonkeyPatch, fake_uvicorn: FakeUvicorn
) -> None:
    monkeypatch.setenv("VT_PORT", "9090")
    monkeypatch.setenv("VT_LOG_LEVEL", "DEBUG")

    entrypoint.main()

    [config] = fake_uvicorn.configs
    assert config["app"] == "vt_api.main:create_app"
    assert config["factory"] is True
    assert (config["host"], config["port"]) == ("127.0.0.1", 9090)
    assert config["log_level"] == "debug"
    assert config["server_header"] is False
    # Time for the open conversation's note before the app's 15 s run out.
    assert config["timeout_graceful_shutdown"] == 12
    # Without a log folder, the console logging uvicorn gives today. (`None` would be no
    # logging set up at all: uvicorn's INFO lines would vanish from `docker logs`.)
    assert config["log_config"] == LOGGING_CONFIG
    [server] = fake_uvicorn.servers
    assert server.runs == 1


def test_the_graceful_shutdown_outlasts_the_conversation_close_within_the_app_wait() -> None:
    """A conversation open when the app closes gives its corrections up to `CLOSE_GRACE_S`, then
    writes its note. uvicorn cancels what still runs after `timeout_graceful_shutdown` and goes on
    to the lifespan without waiting for it: giving up first, it would leave the note's save racing
    the container's close (the Task 9 run, at 10 s each: the session ended 90 ms before uvicorn
    would have cancelled it). After that the lifespan must end before the app's 15 s run out."""
    assert entrypoint.GRACEFUL_SHUTDOWN_S >= CLOSE_GRACE_S + NOTE_SAVE_S
    assert entrypoint.GRACEFUL_SHUTDOWN_S + LIFESPAN_S <= APP_EXIT_S


def test_the_forced_exit_comes_after_the_graceful_shutdown() -> None:
    """Forcing the exit before the graceful shutdown and the lifespan could end would lose the
    open conversation's note, and leave the engines to their death signal."""
    assert lifeline.FORCE_EXIT_AFTER_S >= entrypoint.GRACEFUL_SHUTDOWN_S + LIFESPAN_S


def test_main_logs_to_the_log_dir(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, fake_uvicorn: FakeUvicorn
) -> None:
    monkeypatch.setenv("VT_LOG_DIR", str(tmp_path / "logs"))
    monkeypatch.setenv("VT_LOG_LEVEL", "WARNING")

    entrypoint.main()

    [config] = fake_uvicorn.configs
    assert config["log_config"] == log_config(tmp_path / "logs", "WARNING")
    assert config["log_level"] == "warning"


def test_main_wires_the_lifeline_only_in_local_mode(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, fake_uvicorn: FakeUvicorn, stdin: Stdin
) -> None:
    monkeypatch.setenv("VT_LOCAL_ENGINES_DIR", str(tmp_path))
    monkeypatch.setenv("VT_PORT", "54321")

    run = _run_and_close_stdin(fake_uvicorn, stdin, wait_s=2.0)

    # Watching from before the server runs, and nothing asks it to stop until stdin closes.
    [watcher] = run.new_threads
    assert watcher.daemon
    assert run.stopping_before_eof is False
    assert run.stopping_after_eof is True  # a graceful exit, as Ctrl+C asks for one
    [server] = fake_uvicorn.servers
    assert server.force_exit is False  # never the forced one: the open note gets written
    watcher.join(2.0)
    assert not watcher.is_alive()
    [config] = fake_uvicorn.configs
    assert (config["host"], config["port"]) == ("127.0.0.1", 54321)
    assert config["timeout_graceful_shutdown"] == 12


def test_docker_mode_starts_no_lifeline(
    fake_uvicorn: FakeUvicorn, stdin: Stdin, forced_exits: ForcedExits
) -> None:
    """Docker runs the api with no stdin to speak of (closed or `/dev/null`): it must not stop."""
    run = _run_and_close_stdin(fake_uvicorn, stdin, wait_s=0.3)

    assert run.new_threads == set()
    assert run.stopping_after_eof is False
    assert forced_exits.seconds == []  # nor be forced out


def test_local_mode_forces_the_exit_if_the_graceful_one_hangs(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    fake_uvicorn: FakeUvicorn,
    stdin: Stdin,
    forced_exits: ForcedExits,
) -> None:
    """Final review (anti-goal: "A process outlives the app"): uvicorn's lifespan shutdown has
    no timeout, and the app's 15 s kill died with a crashed app. When stdin ends, the api asks
    for the graceful exit, as before, and arms the forced one."""
    monkeypatch.setenv("VT_LOCAL_ENGINES_DIR", str(tmp_path))

    run = _run_and_close_stdin(fake_uvicorn, stdin, wait_s=2.0)

    assert run.stopping_after_eof is True
    assert forced_exits.started.wait(2.0), "no forced exit was armed"
    assert forced_exits.seconds == [lifeline.FORCE_EXIT_AFTER_S]
    [server] = fake_uvicorn.servers
    assert server.force_exit is False  # uvicorn's own forced exit would skip the note


def test_main_fails_before_serving_on_a_bad_setting(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, fake_uvicorn: FakeUvicorn
) -> None:
    """A broken install (no engines folder) stops the api at once, with the setting named; no
    server, no watcher."""
    monkeypatch.setenv("VT_LOCAL_ENGINES_DIR", str(tmp_path / "missing"))
    before = set(threading.enumerate())

    with pytest.raises(ValidationError, match="local_engines_dir"):
        entrypoint.main()

    assert fake_uvicorn.servers == []
    assert set(threading.enumerate()) - before == set()
