"""Launching the engines (spec: "The process tree"; anti-goal: "A process outlives the app"; plan
Task 4, as amended by the Task 1 rulings): each engine is a direct child of the api, writes to its
own log file, gets a clean environment, and dies with the api even when the api crashes. Plus the
health probe that tells the supervisor an engine is up.

Every child a test starts is reaped before the test's event loop closes: an unreaped child is an
unclosed transport, which `filterwarnings = error` turns into a failure."""

import asyncio
import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time
from collections.abc import AsyncIterator, Callable, Iterator, Mapping, Sequence
from contextlib import closing, suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import httpx2
import pytest

from vt_api.adapters import local_processes
from vt_api.adapters.local_processes import HttpHealthProbe, SubprocessLauncher, free_port
from vt_api.ports.engines import EngineProcess, HealthProbe, ProcessLauncher

PYTHON: str = getattr(sys, "_base_executable", sys.executable)
"""What the launched children run: the base interpreter, a plain program as the real engines are.
On Windows a virtual environment's `python.exe` is a redirector that runs the base one as its own
child, so the pid the launcher sees would not be the program's. The children need only the
standard library."""
VENV_PYTHON = sys.executable
"""The tests' own interpreter, with `vt_api`: the stand-in api (`lifetime_child.py`) runs on it."""
HELPER = Path(__file__).with_name("lifetime_child.py")
WAIT_S = 10.0
"""How long a test waits for a child to end before it fails."""
DIE_WITHIN_S = 3.0
"""How long an engine may outlive its crashed parent (plan, Task 4)."""
SLEEPER = "import time; time.sleep(60)"
PRINT_ENVIRONMENT = "import json, os; print(json.dumps(dict(os.environ)))"
KEY = "router-key-0123"


# ---------------------------------------------------------------- helpers


if sys.platform == "win32":
    import ctypes

    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    _STILL_ACTIVE = 259

    def _running(pid: int) -> bool:
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.restype = ctypes.c_void_p
        kernel32.OpenProcess.argtypes = (ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong)
        kernel32.GetExitCodeProcess.argtypes = (ctypes.c_void_p, ctypes.POINTER(ctypes.c_ulong))
        kernel32.CloseHandle.argtypes = (ctypes.c_void_p,)
        handle = kernel32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        if not handle:
            return False
        try:
            code = ctypes.c_ulong()
            if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return False
            return code.value == _STILL_ACTIVE
        finally:
            kernel32.CloseHandle(handle)

else:

    def _running(pid: int) -> bool:
        """Whether `pid` is a live process. A zombie (dead, not yet reaped by its new parent) is
        not."""
        try:
            stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
        except FileNotFoundError, ProcessLookupError:
            return False
        state = stat.rpartition(")")[2].split()[0]
        return state not in {"Z", "X"}


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _same_folder(reported: str, folder: Path) -> bool:
    """Whether a child's `os.getcwd()` is `folder` (short or resolved names aside)."""
    return Path(reported).samefile(folder)


def _exists(path: Path) -> bool:
    return path.exists()


def _gone_within(pid: int, seconds: float) -> bool:
    deadline = time.monotonic() + seconds
    while _running(pid):
        if time.monotonic() > deadline:
            return False
        time.sleep(0.05)
    return True


class Reaper:
    """Remembers the children a test starts, and ends and reaps them all at teardown."""

    def __init__(self) -> None:
        self._children: list[EngineProcess] = []

    def __call__(self, child: EngineProcess) -> EngineProcess:
        self._children.append(child)
        return child

    async def reap(self) -> None:
        for child in self._children:
            with suppress(OSError):  # it may have ended already
                child.kill()
            await asyncio.wait_for(child.wait(), WAIT_S)


@pytest.fixture
async def reaped() -> AsyncIterator[Reaper]:
    reaper = Reaper()
    yield reaper
    await reaper.reap()


@pytest.fixture
def home(tmp_path: Path) -> Path:
    """The engines' own state folder, under a learner's folder with spaces and accents (Review
    Focus 1)."""
    return tmp_path / "José Pérez" / "engine home"


@pytest.fixture
def logs(tmp_path: Path) -> Path:
    """The log folder, not created yet: `start` creates it."""
    logs = tmp_path / "José Pérez" / "logs and more"
    assert not logs.exists()
    return logs


@pytest.fixture
def launcher(home: Path) -> Iterator[SubprocessLauncher]:
    launcher = SubprocessLauncher(home=home)
    yield launcher
    launcher.close()


async def _run(
    launcher: ProcessLauncher,
    reaped: Reaper,
    argv: Sequence[str],
    log_file: Path,
    env: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> tuple[int, str]:
    """Starts a short child through the port, waits for it, and returns its exit status and
    its log."""
    starting = (
        launcher.start(argv, log_file=log_file, env=env)
        if cwd is None
        else launcher.start(argv, log_file=log_file, env=env, cwd=cwd)
    )
    child = reaped(await starting)
    returncode = await asyncio.wait_for(child.wait(), WAIT_S)
    return returncode, _text(log_file)


# ---------------------------------------------------------------- ports and logs


def test_free_port_is_bindable() -> None:
    port = free_port()

    assert 0 < port < 65536
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", port))  # nothing holds it: an engine can take it


async def test_start_writes_output_to_the_log_file(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    code = "import sys; print('hi'); print('trouble', file=sys.stderr)"

    returncode, log = await _run(launcher, reaped, [PYTHON, "-c", code], logs / "router.log")

    assert returncode == 0
    assert sorted(log.splitlines()) == ["hi", "trouble"]  # stdout and stderr both


async def test_start_appends_to_the_log_file(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """A restarted engine keeps the log of the run that failed: the failure message points at
    that file (Review Focus 2)."""
    log_file = logs / "recognition.log"
    log_file.parent.mkdir(parents=True)
    log_file.write_text("the run that crashed\n", encoding="utf-8")

    _, log = await _run(launcher, reaped, [PYTHON, "-c", "print('the next run')"], log_file)

    assert log.splitlines() == ["the run that crashed", "the next run"]


LOG_LIMIT = 5 * 1024 * 1024
"""`ENGINE_LOG_MAX_BYTES` (`test_engine_logs_rotate_past_five_megabytes` pins it)."""


def _grown_log(log_file: Path, first_line: str, size: int) -> None:
    """A log of `size` bytes that starts with `first_line` (the rest a hole: nothing to write)."""
    log_file.parent.mkdir(parents=True, exist_ok=True)
    with log_file.open("wb") as log:
        log.write(f"{first_line}\n".encode())
        log.truncate(size)


def _first_line(log_file: Path) -> bytes:
    with log_file.open("rb") as log:
        return log.readline()


def _names(folder: Path) -> list[str]:
    return sorted(path.name for path in folder.iterdir())


def test_engine_logs_rotate_past_five_megabytes() -> None:
    """Final review: router.log and recognition.log must not grow without bound."""
    assert local_processes.ENGINE_LOG_MAX_BYTES == LOG_LIMIT


async def test_start_rotates_a_log_larger_than_the_limit(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """At the engine's start, the log is renamed `<name>.1`, whole, and the new run writes a
    fresh one."""
    log_file = logs / "router.log"
    _grown_log(log_file, "the runs before", LOG_LIMIT + 1)

    _, log = await _run(launcher, reaped, [PYTHON, "-c", "print('the next run')"], log_file)

    assert log.splitlines() == ["the next run"]
    rotated = logs / "router.log.1"
    assert rotated.stat().st_size == LOG_LIMIT + 1
    assert _first_line(rotated) == b"the runs before\n"


async def test_rotation_replaces_an_older_rotated_log(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """One old log is kept, no more: at most about twice the limit per engine."""
    log_file = logs / "recognition.log"
    _grown_log(log_file, "the runs before", LOG_LIMIT + 1)
    (logs / "recognition.log.1").write_text("the runs long before\n", encoding="utf-8")

    _, log = await _run(launcher, reaped, [PYTHON, "-c", "print('the next run')"], log_file)

    assert log.splitlines() == ["the next run"]
    assert _first_line(logs / "recognition.log.1") == b"the runs before\n"
    assert _names(logs) == ["recognition.log", "recognition.log.1"]


async def test_start_appends_to_a_log_of_the_limit(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """Only a log larger than the limit rotates."""
    log_file = logs / "router.log"
    _grown_log(log_file, "the runs before", LOG_LIMIT)

    _, log = await _run(launcher, reaped, [PYTHON, "-c", "print('the next run')"], log_file)

    assert _first_line(log_file) == b"the runs before\n"
    assert log.rstrip().endswith("the next run")
    assert log_file.stat().st_size > LOG_LIMIT
    assert not (logs / "router.log.1").exists()


async def test_start_keeps_each_argument_whole(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path, tmp_path: Path
) -> None:
    """Review Focus 1: argv is a list, never a shell string. A binary in a folder with spaces
    and accents starts, and each argument arrives as it was given."""
    script = tmp_path / "José Pérez" / "engines dir" / "echo args.py"
    script.parent.mkdir(parents=True)
    script.write_text("import json, sys\nprint(json.dumps(sys.argv[1:]))\n", encoding="utf-8")
    arguments = [
        r"C:\Users\José Pérez\models\a model.gguf",
        "two words",
        "a;b",
        "$HOME",
        "*",
        "&& echo no",
        "'single'",
        '"double"',
        "",
    ]

    returncode, log = await _run(
        launcher, reaped, [PYTHON, str(script), *arguments], logs / "router.log"
    )

    assert returncode == 0, log
    assert json.loads(log) == arguments


# Task 9 ruling: the official whisper-server.exe reads its arguments in the ANSI code page, so a
# model path under "José Pérez" reaches it as "Jos? P?rez". It runs in the models folder instead,
# with a path relative to it (Hugging Face cache names: ASCII).

PRINT_WHERE = (
    "import json, os, sys; "
    "print(json.dumps([os.getcwd(), open(sys.argv[1], encoding='utf-8').read()]))"
)
"""Prints the child's working folder, and the file its one argument names, opened as given."""


async def test_start_runs_the_child_in_its_working_folder(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path, tmp_path: Path
) -> None:
    """A working folder with spaces and accents: the child runs there, and a relative path in its
    arguments opens the file in it."""
    models = tmp_path / "José Pérez" / "voice tutor" / "models"
    relative = Path("models--ggerganov--whisper.cpp", "snapshots", "5359861c", "ggml-small.bin")
    (models / relative).parent.mkdir(parents=True)
    (models / relative).write_text("the model", encoding="utf-8")

    returncode, log = await _run(
        launcher,
        reaped,
        [PYTHON, "-c", PRINT_WHERE, str(relative)],
        logs / "recognition.log",
        cwd=models,
    )

    assert returncode == 0, log
    where, read = json.loads(log)
    assert _same_folder(where, models)
    assert read == "the model"


async def test_start_without_a_working_folder_keeps_the_apis(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path, tmp_path: Path
) -> None:
    """The router: its paths are absolute, and it runs where the api runs."""
    here = tmp_path / "here.txt"
    here.write_text("found", encoding="utf-8")

    returncode, log = await _run(
        launcher, reaped, [PYTHON, "-c", PRINT_WHERE, str(here)], logs / "router.log"
    )

    assert returncode == 0, log
    assert _same_folder(json.loads(log)[0], Path.cwd())


async def test_start_in_a_missing_working_folder_raises_oserror(
    launcher: SubprocessLauncher, logs: Path, tmp_path: Path
) -> None:
    """As a binary that cannot start: the supervisor counts a failure, with its message."""
    with pytest.raises(OSError):  # noqa: PT011 (the OS's own error, whichever it is)
        await launcher.start(
            [PYTHON, "-c", SLEEPER], log_file=logs / "recognition.log", cwd=tmp_path / "gone"
        )


def _missing(folder: Path) -> Path:
    return folder / ("llama-server.exe" if sys.platform == "win32" else "llama-server")


def _not_a_program(folder: Path) -> Path:
    binary = _missing(folder)
    binary.write_bytes(b"quarantined by an antivirus, or half downloaded\n" * 8)
    binary.chmod(0o755)
    return binary


def _without_exec_bit(folder: Path) -> Path:
    binary = _missing(folder)
    binary.write_text("#!/bin/sh\necho never\n", encoding="utf-8")
    binary.chmod(0o644)
    return binary


@pytest.mark.parametrize(
    "make",
    [
        pytest.param(_missing, id="missing"),
        pytest.param(_not_a_program, id="not a program"),
        pytest.param(
            _without_exec_bit,
            id="no exec bit",
            marks=pytest.mark.skipif(sys.platform == "win32", reason="POSIX permissions"),
        ),
    ],
)
async def test_start_raises_oserror_when_the_binary_cannot_start(
    make: Callable[[Path], Path], launcher: SubprocessLauncher, logs: Path, tmp_path: Path
) -> None:
    """Review Focus 2: the supervisor turns this OSError into a failure that names the binary
    and the log file."""
    folder = tmp_path / "José Pérez" / "engines"
    folder.mkdir(parents=True)
    binary = make(folder)

    with pytest.raises(OSError):  # noqa: PT011 (any OSError: the supervisor reports its text)
        await launcher.start([str(binary), "--port", "1"], log_file=logs / "router.log")


# ---------------------------------------------------------------- the child process


async def test_the_child_is_the_engine_itself(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """No shell or wrapper in between: `pid` is the engine's, and the engine is the api's own
    child, so stopping it stops the engine."""
    code = "import os; print(os.getpid(), os.getppid())"
    child = reaped(await launcher.start([PYTHON, "-c", code], log_file=logs / "router.log"))
    await asyncio.wait_for(child.wait(), WAIT_S)

    pid, parent = _text(logs / "router.log").split()

    assert int(pid) == child.pid
    assert int(parent) == os.getpid()


@pytest.mark.parametrize("stop", ["terminate", "kill"])
async def test_terminate_and_kill_end_the_child(
    stop: str, launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    child = reaped(await launcher.start([PYTHON, "-c", SLEEPER], log_file=logs / "router.log"))
    assert child.pid > 0

    if stop == "terminate":
        child.terminate()
    else:
        child.kill()
    returncode = await asyncio.wait_for(child.wait(), WAIT_S)

    if sys.platform != "win32":
        assert returncode == -(signal.SIGTERM if stop == "terminate" else signal.SIGKILL)
    else:
        assert returncode != 0
    assert await child.wait() == returncode  # asked again: the same answer


@pytest.mark.parametrize("stop", ["terminate", "kill"])
async def test_stopping_a_child_that_has_ended_is_harmless(
    stop: str, launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """An engine can crash just before the supervisor stops it (`aclose` terminates all, then
    kills the rest): that must not raise out of the api's shutdown."""
    child = reaped(await launcher.start([PYTHON, "-c", "pass"], log_file=logs / "router.log"))
    assert await asyncio.wait_for(child.wait(), WAIT_S) == 0

    if stop == "terminate":
        child.terminate()
    else:
        child.kill()

    assert await child.wait() == 0


@pytest.fixture
def lifeline_on_stdin() -> Iterator[None]:
    """The api's stdin as the desktop app gives it: a pipe the app holds open (the api's
    lifeline), with something waiting in it."""
    read_end, write_end = os.pipe()
    os.write(write_end, b"the desktop app's line\n")
    saved = os.dup(0)
    os.dup2(read_end, 0)
    try:
        yield
    finally:
        os.dup2(saved, 0)
        for fd in (saved, read_end, write_end):
            os.close(fd)


@pytest.mark.usefixtures("lifeline_on_stdin")
async def test_children_read_nothing_from_stdin(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """An engine never shares the api's stdin: it would take the lifeline's bytes, or hang on
    them."""
    code = "import sys; print(repr(sys.stdin.buffer.read()))"

    returncode, log = await _run(launcher, reaped, [PYTHON, "-c", code], logs / "router.log")

    assert returncode == 0
    assert log.strip() == "b''"


# ---------------------------------------------------------------- the environment


async def test_start_passes_a_clean_environment(
    monkeypatch: pytest.MonkeyPatch,
    launcher: SubprocessLauncher,
    reaped: Reaper,
    home: Path,
    logs: Path,
) -> None:
    """Task 1 ruling: the router's key goes in the environment, so that its children inherit
    it. Nothing else of llama.cpp's reaches the engines from the api's environment (`LLAMA_*`
    variables set llama-server's options), nor from the learner's own llama.cpp config file and
    model cache: those point into the engines' home."""
    monkeypatch.setenv("LLAMA_API_KEY", "a key the api was started with")
    monkeypatch.setenv("LLAMA_ARG_MODEL", "/elsewhere/model.gguf")
    monkeypatch.setenv("LLAMA_ARG_PORT", "8080")
    monkeypatch.setenv("LLAMA_CACHE", "/home/someone/.cache/llama.cpp")
    monkeypatch.setenv("XDG_CONFIG_HOME", "/home/someone/.config")
    monkeypatch.setenv("APPDATA", r"C:\Users\someone\AppData\Roaming")
    monkeypatch.setenv("VOICE_TUTOR_TEST_INHERITED", "kept")
    given = {"LLAMA_API_KEY": "per-launch key", "VOICE_TUTOR_TEST_GIVEN": "given"}

    _, log = await _run(
        launcher, reaped, [PYTHON, "-c", PRINT_ENVIRONMENT], logs / "router.log", given
    )

    environment = json.loads(log)
    assert environment["LLAMA_API_KEY"] == "per-launch key"
    assert sorted(name for name in environment if name.startswith("LLAMA_")) == [
        "LLAMA_API_KEY",
        "LLAMA_CACHE",
    ]
    assert environment["LLAMA_CACHE"] == str(home / "llama-cache")
    assert environment["XDG_CONFIG_HOME"] == str(home / "config")
    if sys.platform == "win32":
        assert environment["APPDATA"] == str(home / "config")  # llama.cpp's config.ini there
    assert environment["VOICE_TUTOR_TEST_GIVEN"] == "given"
    assert environment["VOICE_TUTOR_TEST_INHERITED"] == "kept"  # the rest is the api's own
    assert environment["PATH"] == os.environ["PATH"]
    assert os.environ["LLAMA_API_KEY"] == "a key the api was started with"  # left as it was


async def test_without_a_home_no_llama_variable_is_inherited(
    monkeypatch: pytest.MonkeyPatch, reaped: Reaper, logs: Path
) -> None:
    monkeypatch.setenv("LLAMA_API_KEY", "a key the api was started with")
    monkeypatch.setenv("LLAMA_CACHE", "/home/someone/.cache/llama.cpp")

    with closing(SubprocessLauncher()) as launcher:
        _, log = await _run(
            launcher, reaped, [PYTHON, "-c", PRINT_ENVIRONMENT], logs / "whisper.log"
        )

    assert [name for name in json.loads(log) if name.startswith("LLAMA_")] == []


# ---------------------------------------------------------------- lifetime


@pytest.fixture
def strays() -> Iterator[list[int]]:
    """Engines a failed test could leave running: stopped at teardown."""
    pids: list[int] = []
    yield pids
    for pid in pids:
        if _running(pid):
            with suppress(OSError):
                os.kill(pid, signal.SIGTERM)


@pytest.mark.parametrize("ending", ["exits", "is killed"])
def test_children_die_with_their_parent(ending: str, tmp_path: Path, strays: list[int]) -> None:
    """The api dies without stopping its engine (`os._exit`, or killed outright as by a crash or
    the task manager): the engine goes with it. The death signal on Linux, the kill-on-close job
    on Windows (spec: "A crash of the api alone kills its engines")."""
    log_file = tmp_path / "José Pérez" / "logs" / "router.log"
    with subprocess.Popen(  # noqa: S603 (our own interpreter and helper)
        [VENV_PYTHON, str(HELPER), str(log_file)], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as api:
        try:
            assert api.stdin is not None
            assert api.stdout is not None
            line = api.stdout.readline()
            if not line:
                pytest.fail(f"the stand-in api started no engine (exit {api.wait(WAIT_S)})")
            engine = int(line)
            strays.append(engine)
            assert _running(engine), "the engine runs while the api does"

            if ending == "exits":
                api.stdin.close()  # the stand-in reads its stdin to the end, then os._exit(0)
            else:
                api.kill()
            api.wait(WAIT_S)
        finally:
            if api.poll() is None:
                api.kill()

    assert _gone_within(engine, DIE_WITHIN_S), "the engine outlived the api"


@pytest.mark.skipif(sys.platform == "win32", reason="PR_SET_PDEATHSIG is Linux's")
async def test_children_get_sigkill_when_the_api_dies(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """The mechanism behind `test_children_die_with_their_parent` on Linux."""
    code = (
        "import ctypes\n"
        "signal = ctypes.c_int(-1)\n"
        "ctypes.CDLL(None, use_errno=True).prctl(2, ctypes.byref(signal))  # PR_GET_PDEATHSIG\n"
        "print(signal.value)\n"
    )

    _, log = await _run(launcher, reaped, [PYTHON, "-c", code], logs / "router.log")

    assert int(log) == signal.SIGKILL


@pytest.mark.skipif(sys.platform == "win32", reason="PR_SET_PDEATHSIG is Linux's")
def test_a_child_whose_api_died_before_its_death_signal_was_set_ends(tmp_path: Path) -> None:
    """The api can die between the fork and the child's `prctl`: the death signal would then
    never come, and the engine would run on as an orphan. The child checks that its parent is
    still the api, and ends itself if not. The race cannot be provoked from outside, so this
    runs the child's setup (private) with a parent pid that is not the child's."""
    from vt_api.adapters.local_processes import _die_with_parent

    ran = tmp_path / "ran"

    result = subprocess.run(  # noqa: S603 (our own interpreter)
        [PYTHON, "-c", f"open({str(ran)!r}, 'w').close()"],
        preexec_fn=_die_with_parent(-1),  # -1: never a parent's pid
        check=False,
    )

    assert result.returncode == -signal.SIGKILL
    assert not ran.exists()  # it never ran the engine


@pytest.mark.skipif(sys.platform == "win32", reason="process groups are POSIX's")
async def test_children_stay_in_the_apis_process_group(
    launcher: SubprocessLauncher, reaped: Reaper, logs: Path
) -> None:
    """On Linux the desktop app stops everything through the api's process group (spec: "The
    process tree"): an engine in a session or group of its own would escape it."""
    code = "import os; print(os.getpgid(0), os.getsid(0))"

    _, log = await _run(launcher, reaped, [PYTHON, "-c", code], logs / "router.log")

    assert log.split() == [str(os.getpgid(0)), str(os.getsid(0))]


@pytest.mark.skipif(sys.platform != "win32", reason="job objects are Windows'")
async def test_closing_the_launcher_kills_its_children(
    home: Path, reaped: Reaper, logs: Path
) -> None:
    launcher = SubprocessLauncher(home=home)
    child = reaped(await launcher.start([PYTHON, "-c", SLEEPER], log_file=logs / "router.log"))

    launcher.close()

    await asyncio.wait_for(child.wait(), WAIT_S)
    launcher.close()  # again: nothing happens


@pytest.mark.skipif(sys.platform != "win32", reason="job objects are Windows'")
async def test_an_engine_that_cannot_join_the_job_is_not_left_running(
    monkeypatch: pytest.MonkeyPatch,
    launcher: SubprocessLauncher,
    logs: Path,
    tmp_path: Path,
    strays: list[int],
) -> None:
    """Outside the job, an engine would outlive the api, and a restart would start another one
    beside it. A start that cannot put its engine in the job fails, and ends (and reaps) the
    process it started."""
    from vt_api.adapters import local_processes

    def refuse(job: object, pid: int) -> None:
        raise PermissionError(13, "Access is denied")

    monkeypatch.setattr(local_processes, "_join_job", refuse)
    pid_file = tmp_path / "engine.pid"
    code = (
        "import os, pathlib, sys, time\n"
        "pathlib.Path(sys.argv[1]).write_text(str(os.getpid()))\n"
        "time.sleep(60)\n"
    )

    with pytest.raises(OSError):  # noqa: PT011 (the join's own error)
        await launcher.start([PYTHON, "-c", code, str(pid_file)], log_file=logs / "router.log")

    await asyncio.sleep(1.0)  # time to write its pid, had it been left running
    if _exists(pid_file):  # else it ended before it wrote it: nothing runs
        engine = int(_text(pid_file))
        strays.append(engine)
        assert _gone_within(engine, DIE_WITHIN_S), "the engine runs outside the job"


def test_close_can_be_called_twice(home: Path) -> None:
    launcher = SubprocessLauncher(home=home)

    launcher.close()
    launcher.close()


# ---------------------------------------------------------------- the health probe


class _Engine(ThreadingHTTPServer):
    """An engine's health routes, on a free loopback port, served from a thread:
    - `/health`: 200 with the key (the router), 401 without it or with another one;
    - `/v1/health`: 200 without a key (whisper-server has none);
    - `/loading`: 503, as llama-server answers while it loads a model;
    - `/hang`: no answer until the test ends;
    - `/drop`: closes the connection without an answer."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _Routes)
        self.authorizations: list[str | None] = []
        self.release = threading.Event()

    def url(self, path: str) -> str:
        return f"http://127.0.0.1:{self.server_port}{path}"


class _Routes(BaseHTTPRequestHandler):
    server: _Engine

    def do_GET(self) -> None:
        authorization = self.headers.get("Authorization")
        self.server.authorizations.append(authorization)
        match self.path:
            case "/health":
                self._answer(200 if authorization == f"Bearer {KEY}" else 401)
            case "/v1/health":
                self._answer(200)
            case "/loading":
                self._answer(503)
            case "/hang":
                self.server.release.wait(WAIT_S)
            case "/drop":
                pass
            case _:
                self._answer(404)

    def _answer(self, status: int) -> None:
        body = json.dumps({"status": "ok"} if status == 200 else {"error": {"code": status}})
        data = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, format: str, *args: object) -> None:
        """Quiet."""


@pytest.fixture
def engine() -> Iterator[_Engine]:
    server = _Engine()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server
    server.release.set()
    server.shutdown()
    server.server_close()
    thread.join(WAIT_S)


@pytest.fixture
async def http() -> AsyncIterator[httpx2.AsyncClient]:
    async with httpx2.AsyncClient(trust_env=False) as client:
        yield client


@pytest.fixture
def probe(http: httpx2.AsyncClient) -> HealthProbe:
    return HttpHealthProbe(http)


async def test_health_probe_is_true_for_200(engine: _Engine, probe: HealthProbe) -> None:
    assert await probe.healthy(engine.url("/health"), KEY) is True
    assert await probe.healthy(engine.url("/v1/health")) is True


@pytest.mark.parametrize(
    ("path", "key"),
    [
        pytest.param("/health", None, id="401 without the key"),
        pytest.param("/health", "another key", id="401 with another key"),
        pytest.param("/loading", KEY, id="503 while a model loads"),
        pytest.param("/missing", KEY, id="404"),
        pytest.param("/drop", KEY, id="no answer"),
    ],
)
async def test_health_probe_is_false_for_anything_else(
    engine: _Engine, probe: HealthProbe, path: str, key: str | None
) -> None:
    assert await probe.healthy(engine.url(path), key) is False


async def test_health_probe_sends_the_key_as_a_bearer_token(
    engine: _Engine, probe: HealthProbe
) -> None:
    await probe.healthy(engine.url("/health"), KEY)
    await probe.healthy(engine.url("/v1/health"))

    assert engine.authorizations == [f"Bearer {KEY}", None]  # no key: no header at all


async def test_health_probe_is_false_on_a_closed_port(probe: HealthProbe) -> None:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    # Nothing listens there now.

    assert await probe.healthy(f"http://127.0.0.1:{port}/health", KEY) is False


async def test_health_probe_gives_up_after_two_seconds(engine: _Engine, probe: HealthProbe) -> None:
    """An engine that accepts the connection but never answers (stuck loading a model) is not
    healthy, and the probe says so in its own 2 s, not the client's default (5 s here)."""
    started = time.monotonic()

    healthy = await asyncio.wait_for(probe.healthy(engine.url("/hang"), KEY), WAIT_S)

    assert healthy is False
    assert 1.5 <= time.monotonic() - started < 4.0


@pytest.mark.parametrize("url", ["not a url", "ftp://127.0.0.1/health", "http://[::1/health"])
async def test_health_probe_never_raises(probe: HealthProbe, url: str) -> None:
    assert await probe.healthy(url, KEY) is False


async def test_health_probe_can_be_cancelled(engine: _Engine, probe: HealthProbe) -> None:
    """The probe never raises for what an engine answers, but a probe that is cancelled (the
    api shutting down during a start) still ends as cancelled."""
    task = asyncio.create_task(probe.healthy(engine.url("/hang"), KEY))
    await asyncio.sleep(0.2)

    task.cancel()

    with pytest.raises(asyncio.CancelledError):
        await task
