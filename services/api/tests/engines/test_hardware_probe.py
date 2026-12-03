"""The hardware probe on the pinned `llama-server` (spec: "The hardware report"; Task 8 ruling): the
GPUs `GET /v1/system` reports are the devices this engine build lists, and where its Vulkan
backend prints the `uma` flag, the flag decides "integrated", never the memory heuristic.

On the maintainer's laptop (Intel Lunar Lake) that is `Vulkan0`, integrated (`uma: 1`). A CI
runner may have no Vulkan device at all; then both sides list none.
"""

import subprocess
from pathlib import Path

import pytest

from vt_api.adapters import system_probe
from vt_api.adapters.system_probe import LocalSystemProbe
from vt_api.domain.engines import GpuDevice, parse_devices, parse_uma

LIST_TIMEOUT_S = 60


def _list_devices(llama_server: Path) -> str:
    """The engine's own answer, asked as the ruling says: verbose first, since `--list-devices`
    lists and exits as soon as it is parsed."""
    done = subprocess.run(  # noqa: S603 (the pinned engine, from the fixture)
        [str(llama_server), "--verbose", "--list-devices"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=LIST_TIMEOUT_S,
        check=True,
    )
    return done.stdout.decode(errors="replace")


def test_the_engine_prints_a_uma_flag_for_each_vulkan_device(llama_server: Path) -> None:
    """The contract the probe relies on: if a later pin stops printing it, the recommendation
    falls back to the heuristic without anyone noticing."""
    text = _list_devices(llama_server)
    vulkan = {d.device_id for d in parse_devices(text) if d.device_id.startswith("Vulkan")}

    assert vulkan <= set(parse_uma(text)), text


async def test_the_probe_reports_the_engine_devices_by_their_uma_flag(
    llama_server: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    text = _list_devices(llama_server)
    devices = parse_devices(text)
    uma = parse_uma(text)

    def the_opposite(device: GpuDevice, ram_total_mb: int) -> bool:
        """The heuristic, made wrong wherever a flag is printed: only the flag can be right."""
        return not uma.get(device.device_id, False)

    monkeypatch.setattr(system_probe, "is_integrated", the_opposite)

    gpus = await LocalSystemProbe(llama_server).gpus()

    assert [(g.name, g.total_mb) for g in gpus] == [(d.name, d.total_mb) for d in devices]
    for gpu, device in zip(gpus, devices, strict=True):
        if device.device_id in uma:
            assert gpu.integrated is uma[device.device_id], (gpu, text)
    lunar_lake = [g for g in gpus if g.name.startswith("Intel(R) Graphics (LNL)")]
    assert all(g.integrated for g in lunar_lake)  # the maintainer's laptop: uma: 1
