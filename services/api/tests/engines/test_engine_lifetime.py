"""No engine outlives the api, with the pinned router (spec: "The process tree"; anti-goal: "A
process outlives the app ... This includes the api, an engine, or a router's child").

The router runs each model in an instance of its own: a child `llama-server`. On Linux the api's
death signal reaches the router only, and a SIGKILLed router cannot stop its instances: each
instance must end by itself when its router dies. These tests start the router as the api does,
with the domain's preset, argv and environment, through `SubprocessLauncher` in a stand-in api
(`unit/lifetime_child.py`). Everything sits under a user folder with spaces and accents (Review
Focus 1). They load Kokoro and the chat model, then kill:
- the router, with SIGKILL, as the death signal does;
- the api itself, so that the whole chain runs: api, death signal, router, instances.

Linux only: the instances are found in /proc. On Windows every descendant of the api is in its
kill-on-close job.
"""

import contextlib
import json
import os
import secrets
import signal
import subprocess
import sys
import time
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from pathlib import Path

import httpx2
import pytest

from vt_api.adapters.local_processes import free_port
from vt_api.domain.engines import RouterModel, llama_argv, llama_env, router_preset

pytestmark = pytest.mark.skipif(
    sys.platform != "linux", reason="finds the router's instances in /proc"
)

PYTHON = sys.executable
HELPER = Path(__file__).parents[1] / "unit" / "lifetime_child.py"
KOKORO = "kokoro"
CHAT = "chat"
CHAT_REQUEST = {
    "model": CHAT,
    "messages": [{"role": "user", "content": "Say hello."}],
    "max_tokens": 16,
    "temperature": 0,
}
SPEECH_REQUEST = {"model": KOKORO, "voice": "af_heart", "input": "Hi.", "response_format": "pcm"}
START_TIMEOUT_S = 120.0
LOAD_TIMEOUT_S = 300.0
"""The first request to a model loads it; a CI runner speaks on its CPU."""
ROUTER_GONE_S = 3.0
INSTANCES_GONE_S = 10.0
LOG_TAIL_LINES = 60


@dataclass(frozen=True, slots=True)
class Router:
    """What the api would start: the router's command line, its environment and its log."""

    argv: list[str]
    env: dict[str, str]
    key: str
    base_url: str
    log_file: Path

    @property
    def auth(self) -> dict[str, str]:
        return {"Authorization": f"Bearer {self.key}"}

    def log_tail(self) -> str:
        if not self.log_file.exists():
            return "(no log)"
        lines = self.log_file.read_text(encoding="utf-8", errors="replace").splitlines()
        return "\n".join(lines[-LOG_TAIL_LINES:])


def _link(file: Path, folder: Path, name: str) -> Path:
    placed = folder / name
    placed.symlink_to(file.resolve())
    return placed


@pytest.fixture
def router(
    llama_server: Path, kokoro_files: tuple[Path, Path], chat_file: Path, tmp_path: Path
) -> Router:
    data = tmp_path / "José Pérez" / "voice-tutor"
    models = data / "models"
    models.mkdir(parents=True)
    kokoro, mmproj = kokoro_files
    preset = data / "run dir" / "models.ini"
    preset.parent.mkdir()
    preset.write_text(
        router_preset(
            [
                RouterModel(
                    alias=KOKORO,
                    model=_link(kokoro, models, "Kokoro F32 (voz).gguf"),
                    mmproj=_link(mmproj, models, "Kokoro mmproj F16.gguf"),
                ),
                RouterModel(alias=CHAT, model=_link(chat_file, models, "modelo de chat.gguf")),
            ]
        ),
        encoding="utf-8",
    )
    key = secrets.token_urlsafe(32)
    port = free_port()
    return Router(
        argv=llama_argv(llama_server, port=port, preset=preset),
        env=llama_env(key),
        key=key,
        base_url=f"http://127.0.0.1:{port}",
        log_file=data / "logs" / "router.log",
    )


# ---------------------------------------------------------------- processes


def _running(pid: int) -> bool:
    """Whether `pid` is a live process; a zombie is not."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError, ProcessLookupError:
        return False
    return stat.rpartition(")")[2].split()[0] not in {"Z", "X"}


def _descendants(pid: int) -> set[int]:
    """Every process that `pid` started, and that those started (Linux: /proc/<pid>/stat)."""
    parents: dict[int, int] = {}
    for stat in Path("/proc").glob("[0-9]*/stat"):
        with contextlib.suppress(OSError, IndexError, ValueError):  # one that ended meanwhile
            parents[int(stat.parent.name)] = int(stat.read_text().rsplit(")", 1)[1].split()[1])
    found: set[int] = set()
    frontier = {pid}
    while frontier:
        frontier = {child for child, parent in parents.items() if parent in frontier} - found
        found |= frontier
    return found


def _left_after(pids: Iterable[int], seconds: float) -> set[int]:
    """The processes of `pids` still running after `seconds` (or sooner, once none is)."""
    deadline = time.monotonic() + seconds
    while (left := {pid for pid in pids if _running(pid)}) and time.monotonic() < deadline:
        time.sleep(0.1)
    return left


@pytest.fixture
def strays() -> Iterator[list[int]]:
    """The router and its instances: whatever a failed test leaves running is killed, one
    process at a time (they share the test's process group)."""
    pids: list[int] = []
    yield pids
    for pid in pids:
        if _running(pid):
            with contextlib.suppress(OSError):
                os.kill(pid, signal.SIGKILL)


def _wait_until_healthy(router: Router, pid: int) -> None:
    deadline = time.monotonic() + START_TIMEOUT_S
    while True:
        if not _running(pid):
            pytest.fail(f"the router exited before it was healthy:\n{router.log_tail()}")
        with contextlib.suppress(httpx2.TransportError):
            if httpx2.get(f"{router.base_url}/health", headers=router.auth, timeout=2.0).is_success:
                return
        if time.monotonic() > deadline:
            pytest.fail(f"the router was not healthy in {START_TIMEOUT_S} s:\n{router.log_tail()}")
        time.sleep(0.2)


def _load_both(router: Router) -> None:
    """Kokoro and the chat model, each in its own instance."""
    with httpx2.Client(
        base_url=router.base_url, headers=router.auth, timeout=LOAD_TIMEOUT_S, trust_env=False
    ) as client:
        chat = client.post("/v1/chat/completions", json=CHAT_REQUEST)
        speech = client.post("/v1/audio/speech", json=SPEECH_REQUEST)
    assert chat.status_code == httpx2.codes.OK, f"{chat.text}\n{router.log_tail()}"
    assert speech.status_code == httpx2.codes.OK, f"{speech.text}\n{router.log_tail()}"


# ---------------------------------------------------------------- the tests


@pytest.mark.parametrize("killed", ["the router", "the api"])
def test_router_instances_end_with_the_router(
    killed: str, router: Router, strays: list[int]
) -> None:
    with subprocess.Popen(  # noqa: S603 (our own interpreter and helper)
        [
            PYTHON,
            str(HELPER),
            str(router.log_file),
            json.dumps(router.argv),
            json.dumps(router.env),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as api:
        try:
            assert api.stdout is not None
            line = api.stdout.readline()
            if not line:
                pytest.fail(f"the stand-in api started no router (exit {api.wait(10)})")
            router_pid = int(line)
            strays.append(router_pid)
            _wait_until_healthy(router, router_pid)
            _load_both(router)
            instances = _descendants(router_pid)
            strays.extend(instances)
            assert len(instances) >= 2, f"Kokoro's and the chat model's instances: {instances}"
            assert all(_running(pid) for pid in instances), instances

            if killed == "the router":
                os.kill(router_pid, signal.SIGKILL)  # what the api's death signal does
            else:
                api.kill()  # the api crashes; the kernel SIGKILLs the router

            assert not _left_after([router_pid], ROUTER_GONE_S), "the router outlived the api"
            left = _left_after(instances, INSTANCES_GONE_S)
            assert not left, (
                f"instances {sorted(left)} of {sorted(instances)} outlived their router "
                f"by {INSTANCES_GONE_S} s:\n{router.log_tail()}"
            )
        finally:
            if api.poll() is None:
                api.kill()
