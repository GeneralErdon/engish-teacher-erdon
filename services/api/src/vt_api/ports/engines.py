"""Ports for the engines of local mode: starting a process, and asking whether it answers."""

from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Protocol


class EngineProcess(Protocol):
    @property
    def pid(self) -> int: ...

    async def wait(self) -> int:
        """Its exit status, once it has exited."""
        ...

    def terminate(self) -> None:
        """Ask it to stop. Does nothing once it has exited."""
        ...

    def kill(self) -> None:
        """Does nothing once it has exited."""
        ...


class ProcessLauncher(Protocol):
    async def start(
        self,
        argv: Sequence[str],
        *,
        log_file: Path,
        env: Mapping[str, str] | None = None,
        cwd: Path | None = None,
    ) -> EngineProcess:
        """Start `argv` in `cwd` (default: the api's), with its output appended to `log_file`
        and `env` added to its environment. It never outlives the api. Raises `OSError` when it
        cannot start."""
        ...


class HealthProbe(Protocol):
    async def healthy(self, url: str, api_key: str | None = None) -> bool:
        """Whether `GET url` answers 200; never raises."""
        ...
