"""This computer's hardware, for the first-run screen's recommendation.

The GPUs are exactly the devices the engines will use: `llama-server --list-devices --verbose`
lists them, and at debug level ggml's Vulkan backend says which ones share the system's memory
(`uma: 1`). Where it does not say, the memory heuristic decides (`is_integrated`).
"""

import asyncio
import logging
import os
import shutil
import sys
from contextlib import suppress
from pathlib import Path

from vt_api.domain.engines import is_integrated, parse_devices, parse_uma
from vt_contracts.local import GpuInfo

logger = logging.getLogger(__name__)

LIST_DEVICES_TIMEOUT_S = 10.0
_MIB = 1024 * 1024
_CREATE_NO_WINDOW = 0x08000000


class LocalSystemProbe:
    def __init__(self, llama_server: Path) -> None:
        self._llama_server = llama_server

    async def gpus(self) -> list[GpuInfo]:
        """Never raises: a binary that is missing, cannot run or hangs gives no GPUs."""
        text = await self._list_devices()
        if text is None:
            return []
        uma = parse_uma(text)
        ram_total = self.ram_mb()[0]
        return [
            GpuInfo(
                name=device.name,
                total_mb=device.total_mb,
                free_mb=device.free_mb,
                integrated=uma.get(device.device_id, is_integrated(device, ram_total)),
            )
            for device in parse_devices(text)
        ]

    async def _list_devices(self) -> str | None:
        environment = {k: v for k, v in os.environ.items() if not k.upper().startswith("LLAMA_")}
        extra = {"creationflags": _CREATE_NO_WINDOW} if sys.platform == "win32" else {}
        try:
            process = await asyncio.create_subprocess_exec(
                str(self._llama_server),
                "--verbose",  # before: --list-devices exits as soon as it is read
                "--list-devices",
                stdin=asyncio.subprocess.DEVNULL,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.STDOUT,
                env=environment,
                **extra,  # type: ignore[arg-type]
            )
        except OSError as error:
            logger.warning("Could not list the GPUs with %s: %s", self._llama_server, error)
            return None
        try:
            output, _ = await asyncio.wait_for(process.communicate(), LIST_DEVICES_TIMEOUT_S)
        except TimeoutError:
            logger.warning("%s --list-devices did not finish: no GPU listed", self._llama_server)
            with suppress(ProcessLookupError):
                process.kill()
            await process.wait()
            return None
        if process.returncode != 0:
            logger.warning(
                "%s --list-devices exited with %s", self._llama_server, process.returncode
            )
            return None
        return output.decode(errors="replace")

    def ram_mb(self) -> tuple[int, int]:
        """(total, available) system memory."""
        if sys.platform == "win32":  # pragma: no cover (the Windows job runs it)
            return _windows_memory()
        meminfo = Path("/proc/meminfo")
        values: dict[str, int] = {}
        with suppress(OSError):
            for line in meminfo.read_text().splitlines():
                key, _, rest = line.partition(":")
                with suppress(ValueError, IndexError):
                    values[key] = int(rest.split()[0]) // 1024  # kB → MiB
        if "MemTotal" in values:
            return values["MemTotal"], values.get("MemAvailable", values["MemTotal"])
        total = (  # pragma: no cover (Linux always has /proc/meminfo)
            os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") // _MIB
        )
        return total, total  # pragma: no cover

    def disk_free_mb(self, path: Path) -> int:
        return shutil.disk_usage(path).free // _MIB


def _windows_memory() -> tuple[int, int]:  # pragma: no cover (Windows only)
    import ctypes
    from ctypes import wintypes

    class MemoryStatus(ctypes.Structure):
        _fields_ = [
            ("dwLength", wintypes.DWORD),
            ("dwMemoryLoad", wintypes.DWORD),
            ("ullTotalPhys", ctypes.c_ulonglong),
            ("ullAvailPhys", ctypes.c_ulonglong),
            ("ullTotalPageFile", ctypes.c_ulonglong),
            ("ullAvailPageFile", ctypes.c_ulonglong),
            ("ullTotalVirtual", ctypes.c_ulonglong),
            ("ullAvailVirtual", ctypes.c_ulonglong),
            ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
        ]

    status = MemoryStatus()
    status.dwLength = ctypes.sizeof(MemoryStatus)
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status))  # type: ignore[attr-defined,unused-ignore]
    return status.ullTotalPhys // _MIB, status.ullAvailPhys // _MIB
