"""Engines as child processes that never outlive the api (spec: "The process tree").

- **Linux:** each engine gets `PR_SET_PDEATHSIG` = SIGKILL, so the kernel kills it when the api
  dies, however it dies.
- **Windows:** each engine joins the api's job object, created with kill-on-job-close: when the
  api's last handle to it closes (its exit or its crash), Windows ends every engine. No console
  window ever opens.

Engines read nothing from stdin, write their output to a log file, and get the api's environment
without any `LLAMA_*` variable, so a developer's or a user's llama.cpp settings never leak in.
"""

import asyncio
import os
import signal
import socket
import sys
from collections.abc import Mapping, Sequence
from contextlib import suppress
from pathlib import Path
from typing import Any

import httpx2

from vt_api.ports.engines import EngineProcess

HEALTH_TIMEOUT_S = 2.0


def free_port() -> int:
    """A loopback port nothing listens on right now."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


class _Process:
    """An engine. Stopping one that has already exited does nothing."""

    def __init__(self, process: asyncio.subprocess.Process) -> None:
        self._process = process

    @property
    def pid(self) -> int:
        return self._process.pid

    async def wait(self) -> int:
        return await self._process.wait()

    def terminate(self) -> None:
        with suppress(ProcessLookupError):
            self._process.terminate()

    def kill(self) -> None:
        with suppress(ProcessLookupError):
            self._process.kill()


class SubprocessLauncher:
    """Starts engines bound to the api's life. `home` holds the engines' own state: llama.cpp's
    cache and config folders point there instead of the user's."""

    def __init__(self, *, home: Path | None = None) -> None:
        self._home = home
        self._job: Any = _windows_job() if sys.platform == "win32" else None  # pragma: no cover

    async def start(
        self,
        argv: Sequence[str],
        *,
        log_file: Path,
        env: Mapping[str, str] | None = None,
        cwd: Path | None = None,
    ) -> EngineProcess:
        log_file.parent.mkdir(parents=True, exist_ok=True)
        _rotate(log_file)
        environment = self._environment(env)
        with log_file.open("ab") as log:
            if sys.platform == "win32":  # pragma: no cover (the Windows job runs it)
                process = await asyncio.create_subprocess_exec(
                    *argv,
                    stdin=asyncio.subprocess.DEVNULL,
                    stdout=log,
                    stderr=asyncio.subprocess.STDOUT,
                    env=environment,
                    cwd=cwd,
                    creationflags=_CREATE_NO_WINDOW,
                )
                try:
                    _join_job(self._job, process.pid)
                except OSError:  # outside the job it could outlive the api: never keep it
                    with suppress(ProcessLookupError):
                        process.kill()
                    await process.wait()
                    raise
            else:
                process = await asyncio.create_subprocess_exec(
                    *argv,
                    stdin=asyncio.subprocess.DEVNULL,
                    stdout=log,
                    stderr=asyncio.subprocess.STDOUT,
                    env=environment,
                    cwd=cwd,
                    preexec_fn=_die_with_parent(os.getpid()),
                )
        return _Process(process)

    def close(self) -> None:
        """Windows: close the job, which ends every engine still in it. Idempotent."""
        job, self._job = self._job, None
        if job is not None:  # pragma: no cover (Windows only)
            _close_job(job)

    def _environment(self, extra: Mapping[str, str] | None) -> dict[str, str]:
        environment = {k: v for k, v in os.environ.items() if not k.upper().startswith("LLAMA_")}
        if self._home is not None:
            cache, config = self._home / "llama-cache", self._home / "config"
            for folder in (cache, config):
                folder.mkdir(parents=True, exist_ok=True)
            environment["LLAMA_CACHE"] = str(cache)
            environment["XDG_CONFIG_HOME"] = str(config)
            if sys.platform == "win32":  # pragma: no cover
                environment["APPDATA"] = str(config)  # where llama.cpp reads config.ini there
        environment.update(extra or {})
        return environment


class HttpHealthProbe:
    def __init__(self, http: httpx2.AsyncClient) -> None:
        self._http = http

    async def healthy(self, url: str, api_key: str | None = None) -> bool:
        headers = {"Authorization": f"Bearer {api_key}"} if api_key is not None else {}
        try:
            response = await self._http.get(url, headers=headers, timeout=HEALTH_TIMEOUT_S)
        except Exception:
            return False
        return response.status_code == 200


# ---------------------------------------------------------------- Linux

_PR_SET_PDEATHSIG = 1

ENGINE_LOG_MAX_BYTES = 5 * 1024 * 1024
"""An engine's log larger than this becomes `<name>.1` when the engine starts (as the app's
api-console.log does): the logs of a learner's data folder never grow without bound."""


def _rotate(log_file: Path) -> None:
    with suppress(FileNotFoundError):
        if log_file.stat().st_size > ENGINE_LOG_MAX_BYTES:
            log_file.replace(log_file.with_name(log_file.name + ".1"))


def _die_with_parent(parent: int) -> Any:
    """Run in the child between fork and exec: SIGKILL when the api dies.

    `prctl` is looked up here, in the parent: loading a library in the forked child of a
    threaded process can deadlock on the loader's lock."""
    import ctypes

    prctl = ctypes.CDLL(None, use_errno=True).prctl

    def preexec() -> None:  # pragma: no cover (runs in the forked child)
        prctl(_PR_SET_PDEATHSIG, signal.SIGKILL)
        if os.getppid() != parent:  # the api died before the line above
            os.kill(os.getpid(), signal.SIGKILL)

    return preexec


# ---------------------------------------------------------------- Windows

_CREATE_NO_WINDOW = 0x08000000
_JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000
_JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9
_PROCESS_SET_QUOTA = 0x0100
_PROCESS_TERMINATE = 0x0001


def _windows_job() -> Any:  # pragma: no cover (Windows only)
    import ctypes
    from ctypes import wintypes

    class IoCounters(ctypes.Structure):
        _fields_ = [(name, ctypes.c_ulonglong) for name in (
            "ReadOperationCount", "WriteOperationCount", "OtherOperationCount",
            "ReadTransferCount", "WriteTransferCount", "OtherTransferCount",
        )]  # fmt: skip

    class BasicLimits(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_longlong),
            ("PerJobUserTimeLimit", ctypes.c_longlong),
            ("LimitFlags", wintypes.DWORD),
            ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t),
            ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t),
            ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class ExtendedLimits(ctypes.Structure):
        _fields_ = [
            ("BasicLimitInformation", BasicLimits),
            ("IoInfo", IoCounters),
            ("ProcessMemoryLimit", ctypes.c_size_t),
            ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t),
            ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)  # type: ignore[attr-defined,unused-ignore]
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())  # type: ignore[attr-defined,unused-ignore]
    limits = ExtendedLimits()
    limits.BasicLimitInformation.LimitFlags = _JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    if not kernel32.SetInformationJobObject(
        wintypes.HANDLE(job),
        _JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
        ctypes.byref(limits),
        ctypes.sizeof(limits),
    ):
        raise ctypes.WinError(ctypes.get_last_error())  # type: ignore[attr-defined,unused-ignore]
    return job


def _join_job(job: Any, pid: int) -> None:  # pragma: no cover (Windows only)
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)  # type: ignore[attr-defined,unused-ignore]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    handle = kernel32.OpenProcess(_PROCESS_SET_QUOTA | _PROCESS_TERMINATE, False, pid)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())  # type: ignore[attr-defined,unused-ignore]
    try:
        if not kernel32.AssignProcessToJobObject(wintypes.HANDLE(job), wintypes.HANDLE(handle)):
            raise ctypes.WinError(ctypes.get_last_error())  # type: ignore[attr-defined,unused-ignore]
    finally:
        kernel32.CloseHandle(wintypes.HANDLE(handle))


def _close_job(job: Any) -> None:  # pragma: no cover (Windows only)
    import ctypes
    from ctypes import wintypes

    ctypes.WinDLL("kernel32").CloseHandle(wintypes.HANDLE(job))  # type: ignore[attr-defined,unused-ignore]
