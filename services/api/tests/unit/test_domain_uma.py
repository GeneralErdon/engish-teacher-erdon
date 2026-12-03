"""The GPU facts the hardware report reads from `llama-server --list-devices --verbose` (Task 8
ruling): each device's id (`Vulkan0`), and ggml's `uma` flag, which says whether a Vulkan GPU
shares the system's memory. The flag decides "integrated" where it is printed; the
`is_integrated` heuristic stays the fallback (CUDA and ROCm builds print no such line), so a
16 GB discrete card in a 32 GB PC is not capped as an integrated one.
"""

import pytest

from vt_api.domain.engines import GpuDevice, parse_devices, parse_uma

# `llama-server --list-devices --verbose` on the maintainer's laptop, pinned b12556 (the ruling).
LUNAR_LAKE_UMA = (
    "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver)"
    " | uma: 1 | rebar: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared memory: 65536"
    " | int dot: 1 | matrix cores: none"
)
LUNAR_LAKE_DEVICES = (
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n"
)
VERBOSE_OUTPUT = (
    "0.00.000.912 I build: 12556 (4b1d3e7f) with cc (GCC) for x86_64-linux-gnu\n"
    "0.00.012.307 I load_backend: loaded RPC backend from /opt/voice tutor/llama/libggml-rpc.so\n"
    "0.00.055.103 I ggml_vulkan: Found 1 Vulkan devices:\n"
    f"{LUNAR_LAKE_UMA}\n"
    "0.00.061.004 I load_backend: loaded Vulkan backend from"
    " /opt/voice tutor/llama/libggml-vulkan.so\n" + LUNAR_LAKE_DEVICES
)


def _uma_line(index: int, name: str, uma: str, *, stamp: str = "0.00.055.654 D ") -> str:
    return (
        f"{stamp}ggml_vulkan: {index} = {name} (Mesa driver) | uma: {uma} | rebar: 1 | fp16: 1"
        " | warp size: 32"
    )


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        pytest.param(LUNAR_LAKE_UMA, {"Vulkan0": True}, id="the laptop's line"),
        pytest.param(VERBOSE_OUTPUT, {"Vulkan0": True}, id="the whole verbose output"),
        pytest.param(
            VERBOSE_OUTPUT.replace("\n", "\r\n"), {"Vulkan0": True}, id="Windows line endings"
        ),
        pytest.param(_uma_line(0, "AMD Radeon RX 7800 XT", "0"), {"Vulkan0": False}, id="uma: 0"),
        pytest.param(
            _uma_line(0, "Intel(R) Graphics (LNL)", "1", stamp=""),
            {"Vulkan0": True},
            id="without the verbose time stamp",
        ),
        pytest.param(
            _uma_line(0, "NVIDIA GeForce RTX 4070 Laptop GPU", "0")
            + "\n"
            + _uma_line(1, "AMD Radeon(TM) 780M Graphics", "1"),
            {"Vulkan0": False, "Vulkan1": True},
            id="two GPUs, matched by index",
        ),
        pytest.param(
            _uma_line(1, "AMD Radeon(TM) 780M Graphics", "1"),
            {"Vulkan1": True},
            id="only the second GPU's line",
        ),
        pytest.param(LUNAR_LAKE_DEVICES, {}, id="no uma line (a CUDA or ROCm build)"),
        pytest.param("", {}, id="no output"),
    ],
)
def test_parse_uma(text: str, expected: dict[str, bool]) -> None:
    assert parse_uma(text) == expected


@pytest.mark.parametrize(
    "garbage",
    [
        "ggml_vulkan: Found 1 Vulkan devices:",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: 2 | fp16: 1",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: yes | fp16: 1",
        "0.00.055.654 D ggml_vulkan: x = Intel(R) Graphics (LNL) | uma: 1 | fp16: 1",
        "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | fp16: 1",
        "uma: 1",
        "  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free) | uma: 1",
    ],
)
def test_parse_uma_ignores_anything_else(garbage: str) -> None:
    assert parse_uma(garbage) == {}
    assert parse_uma(f"{garbage}\n{LUNAR_LAKE_UMA}\n{garbage}") == {"Vulkan0": True}


def test_parse_devices_fills_the_device_id() -> None:
    """The id is the line's prefix: the key `parse_uma` gives its flags under."""
    two = (
        "Available devices:\n"
        "  Vulkan0: NVIDIA GeForce RTX 4070 Laptop GPU (8188 MiB, 7800 MiB free)\n"
        "  Vulkan1: AMD Radeon(TM) 780M Graphics (16384 MiB, 15000 MiB free)\n"
    )
    cuda = "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11000 MiB free)\n"

    assert [d.device_id for d in parse_devices(LUNAR_LAKE_DEVICES)] == ["Vulkan0"]
    assert [d.device_id for d in parse_devices(VERBOSE_OUTPUT)] == ["Vulkan0"]
    assert [d.device_id for d in parse_devices(two)] == ["Vulkan0", "Vulkan1"]
    assert [d.device_id for d in parse_devices(cuda)] == ["CUDA0"]


def test_the_device_id_takes_no_part_in_equality() -> None:
    """Task 3's tests compare devices without it (the ruling)."""
    parsed = parse_devices(LUNAR_LAKE_DEVICES)

    assert parsed == [GpuDevice(name="Intel(R) Graphics (LNL)", total_mb=23699, free_mb=15088)]
    assert GpuDevice(name="GPU", total_mb=1, free_mb=1).device_id == ""
    assert GpuDevice("GPU", 1, 1, device_id="Vulkan0") == GpuDevice("GPU", 1, 1, device_id="CUDA0")


def test_a_parsed_device_and_its_uma_flag_meet_by_id() -> None:
    """What the probe does with the two: the flag of each device, by its id."""
    uma = parse_uma(VERBOSE_OUTPUT)

    assert [uma.get(d.device_id) for d in parse_devices(VERBOSE_OUTPUT)] == [True]
