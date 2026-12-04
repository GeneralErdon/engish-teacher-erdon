"""The api as a process, in local mode (spec: "The process tree"; anti-goals: "A process outlives
the app", "A conversation's note is lost on exit", "Anything on the computer other than the app
can use the local api"). The real entry point, uvicorn and lifeline run in a child process on a
stand-in app (`local_api.py`); its stdin is a pipe, as the desktop app gives it."""

import os
import signal
import socket
import subprocess
import sys
import time
from collections.abc import Iterator
from contextlib import suppress
from pathlib import Path
from typing import IO

import httpx2 as httpx
import pytest
from websockets.exceptions import ConnectionClosed, InvalidStatus
from websockets.sync.client import connect

RUNNER = Path(__file__).with_name("local_api.py")
STARTUP_S = 30.0
EXIT_S = 15.0
"""What the desktop app waits after closing the api's stdin, before it kills the process tree."""

# A stand-in for the desktop app: starts the api with a pipe on its stdin, says the api's pid,
# and holds the pipe open until it dies.
APP = (
    "import subprocess, sys\n"
    "api = subprocess.Popen(sys.argv[1:], stdin=subprocess.PIPE,"
    " stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
    "print(api.pid, flush=True)\n"
    "api.wait()\n"
)


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
        return port


class Api:
    """The paths and environment of one api process."""

    def __init__(self, tmp_path: Path, *, local: bool, force_s: float | None = None) -> None:
        """With `force_s`, its shutdown hangs, and the forced exit comes after `force_s`."""
        self.port = _free_port()
        self.record = tmp_path / "record.txt"
        self.log_dir = tmp_path / "logs"
        self.argv = [sys.executable, str(RUNNER), str(self.record)]
        if force_s is not None:
            self.argv.append(str(force_s))
        engines = tmp_path / "engines"
        engines.mkdir()
        self.env = {
            **os.environ,  # without VT_*: the autouse fixture removed them
            "VT_HOST": "127.0.0.1",
            "VT_PORT": str(self.port),
            "VT_LOG_DIR": str(self.log_dir),
            **({"VT_LOCAL_ENGINES_DIR": str(engines)} if local else {}),
        }
        self.cwd = tmp_path  # no `.env` there
        self.base = f"http://127.0.0.1:{self.port}"

    def start(self, stdin: int | IO[bytes] | None) -> subprocess.Popen[bytes]:
        return subprocess.Popen(  # noqa: S603 (our own interpreter and script)
            self.argv,
            stdin=stdin,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            cwd=self.cwd,
            env=self.env,
        )

    def steps(self) -> list[str]:
        return self.record.read_text(encoding="utf-8").splitlines() if self.record.exists() else []

    def log(self) -> str:
        api_log = self.log_dir / "api.log"
        return api_log.read_text(encoding="utf-8") if api_log.exists() else "(no api.log)"

    def wait_until_up(self, alive: subprocess.Popen[bytes] | None = None) -> None:
        deadline = time.monotonic() + STARTUP_S
        while time.monotonic() < deadline:
            if alive is not None and alive.poll() is not None:
                pytest.fail(f"the api exited with {alive.returncode}:\n{self.log()}")
            with suppress(httpx.TransportError):
                if httpx.get(f"{self.base}/healthz", timeout=1.0).status_code == 200:
                    return
            time.sleep(0.1)
        pytest.fail(f"the api did not answer in {STARTUP_S} s:\n{self.log()}")

    def wait_for(self, step: str, timeout_s: float = EXIT_S) -> None:
        deadline = time.monotonic() + timeout_s
        while step not in self.steps():
            if time.monotonic() > deadline:
                pytest.fail(f"no {step!r} in {timeout_s} s; steps {self.steps()}:\n{self.log()}")
            time.sleep(0.05)


@pytest.fixture
def stray_pids() -> Iterator[list[int]]:
    """Processes a failed test could leave behind: stopped at teardown."""
    pids: list[int] = []
    yield pids
    for pid in pids:
        with suppress(ProcessLookupError, PermissionError):
            os.kill(pid, signal.SIGTERM)


def test_closing_stdin_shuts_the_api_down_gracefully(tmp_path: Path) -> None:
    api = Api(tmp_path, local=True)

    with api.start(subprocess.PIPE) as process:
        try:
            api.wait_until_up(process)
            with connect(f"ws://127.0.0.1:{api.port}/test/conversation") as conversation:
                assert conversation.recv(timeout=5) == "ready"
                assert process.stdin is not None
                process.stdin.close()  # the desktop app is closing

                with pytest.raises(ConnectionClosed):
                    conversation.recv(timeout=EXIT_S)
            returncode = process.wait(timeout=EXIT_S)
        finally:
            if process.poll() is None:
                process.kill()

    assert returncode == 0, api.log()
    # The open conversation finished writing its note before the lifespan ended (the container
    # closes there), and the process ended by itself.
    assert api.steps() == ["started", "note written", "lifespan shutdown", "exited"]
    log = api.log()
    assert "Shutting down" in log
    assert "Finished server process" in log
    assert "timeout graceful shutdown exceeded" not in log


def test_a_crash_of_the_app_stops_the_api(tmp_path: Path, stray_pids: list[int]) -> None:
    """The app is killed: nothing closes the pipe but the system. The api still stops, and
    gracefully."""
    api = Api(tmp_path, local=True)
    with subprocess.Popen(  # noqa: S603 (our own interpreter)
        [sys.executable, "-c", APP, *api.argv],
        stdout=subprocess.PIPE,
        cwd=api.cwd,
        env=api.env,
    ) as app:
        try:
            assert app.stdout is not None
            stray_pids.append(int(app.stdout.readline()))
            api.wait_until_up()
        finally:
            app.kill()

    api.wait_for("exited")
    assert api.steps() == ["started", "lifespan shutdown", "exited"]


FORCE_S = 1.0
"""The forced exit's delay in the stand-in, for the real `FORCE_EXIT_AFTER_S`."""


def test_a_shutdown_that_hangs_is_forced_out(tmp_path: Path) -> None:
    """Final review (anti-goal: "A process outlives the app"): the app is gone, its 15 s kill
    with it, and the api's graceful shutdown hangs (here, its lifespan: uvicorn gives that no
    timeout). The forced exit armed when stdin ended still ends the api, with status 1. The
    stand-in arms it with its real delay, and lets it fire after `FORCE_S`."""
    api = Api(tmp_path, local=True, force_s=FORCE_S)

    with api.start(subprocess.PIPE) as process:
        try:
            api.wait_until_up(process)
            assert process.stdin is not None
            process.stdin.close()  # the app is gone
            closed = time.monotonic()
            api.wait_for("lifespan shutdown")
            try:
                returncode = process.wait(timeout=EXIT_S)
            except subprocess.TimeoutExpired:
                pytest.fail(f"the api still runs {EXIT_S} s after its stdin closed: {api.steps()}")
            took = time.monotonic() - closed
        finally:
            if process.poll() is None:
                process.kill()

    assert returncode == 1, api.log()
    assert took >= FORCE_S  # not before its time: the graceful shutdown had its chance
    assert sorted(api.steps()) == ["forced exit armed: 20 s", "lifespan shutdown", "started"]


def test_a_stdin_closed_during_startup_still_shuts_down_gracefully(tmp_path: Path) -> None:
    """The app closed (or crashed) while the api was starting: the api does not run on, and its
    lifespan still ends (it will stop the engines it started)."""
    api = Api(tmp_path, local=True)

    with api.start(subprocess.DEVNULL) as process:
        try:
            returncode = process.wait(timeout=STARTUP_S)
        finally:
            if process.poll() is None:
                process.kill()

    assert returncode == 0, api.log()
    assert api.steps() == ["started", "lifespan shutdown", "exited"]


def test_docker_mode_runs_on_without_a_stdin(tmp_path: Path) -> None:
    """In Docker the api's stdin is `/dev/null` (no `-i`): it must keep serving."""
    api = Api(tmp_path, local=False)

    with api.start(subprocess.DEVNULL) as process:
        try:
            api.wait_until_up(process)
            time.sleep(1.0)
            assert process.poll() is None
            other_name = {"Host": "voice-tutor.lan"}
            assert httpx.get(f"{api.base}/healthz", headers=other_name).status_code == 200
            process.terminate()  # `docker stop`
            process.wait(timeout=EXIT_S)
        finally:
            if process.poll() is None:
                process.kill()

    # Gracefully, as today. (uvicorn then re-raises the signal: the exit status is -SIGTERM.)
    if sys.platform != "win32":  # Windows has no SIGTERM to handle: it ends the process
        assert api.steps()[:2] == ["started", "lifespan shutdown"], api.log()


def test_local_mode_refuses_other_hosts_over_the_network(tmp_path: Path) -> None:
    """Through the real server: a page whose name was rebound to 127.0.0.1 reaches the api's
    port, but sends its own name."""
    api = Api(tmp_path, local=True)

    with api.start(subprocess.PIPE) as process:
        try:
            api.wait_until_up(process)
            rebound = {"Host": f"evil.example:{api.port}"}
            assert httpx.get(f"{api.base}/healthz", headers=rebound).status_code == 400
            assert httpx.get(f"{api.base}/healthz").status_code == 200

            with socket.create_connection(("127.0.0.1", api.port)) as sock:
                url = f"ws://evil.example:{api.port}/test/conversation"
                with pytest.raises(InvalidStatus) as refused:
                    connect(url, sock=sock, origin=None).close()
            assert refused.value.response.status_code == 400
        finally:
            if process.stdin is not None:
                process.stdin.close()
            process.wait(timeout=EXIT_S)
