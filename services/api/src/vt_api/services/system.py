"""`GET /v1/system`: this computer's hardware and the chat model it is fit for."""

from pathlib import Path

import anyio

from vt_api.domain.recommend import recommend
from vt_api.ports.system import SystemProbe
from vt_api.services.engines import EngineSupervisor
from vt_contracts.local import SystemReport


class SystemService:
    def __init__(self, probe: SystemProbe, supervisor: EngineSupervisor, models_dir: Path) -> None:
        self._probe = probe
        self._supervisor = supervisor
        self._models_dir = models_dir

    async def report(self) -> SystemReport:
        gpus = await self._probe.gpus()
        ram_total, ram_available = await anyio.to_thread.run_sync(self._probe.ram_mb)
        disk_free = await anyio.to_thread.run_sync(self._probe.disk_free_mb, self._models_dir)
        return SystemReport(
            gpus=gpus,
            ram_total_mb=ram_total,
            ram_available_mb=ram_available,
            disk_free_mb=disk_free,
            recommendation=recommend(gpus),
            engines=self._supervisor.status(),
        )

    def disk_free_mb(self) -> int:
        return self._probe.disk_free_mb(self._models_dir)
