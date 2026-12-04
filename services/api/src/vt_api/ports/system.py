"""Port for what the computer has: its GPUs, memory and disk."""

from pathlib import Path
from typing import Protocol

from vt_contracts.local import GpuInfo


class SystemProbe(Protocol):
    async def gpus(self) -> list[GpuInfo]:
        """The GPUs the engines can use; never raises: none on any failure."""
        ...

    def ram_mb(self) -> tuple[int, int]:
        """(total, available) system memory."""
        ...

    def disk_free_mb(self, path: Path) -> int: ...
