"""`LocalSystemProbe`: the hardware of the computer the all-in-one app runs on (spec: "The hardware
report"; plan Task 8 and its ruling).

The GPUs are exactly the devices the engine will use: `<llama-server> --verbose --list-devices`,
with stderr merged into stdout, where b12556 prints `Vulkan0: <name> (<total> MiB, <free> MiB
free)` and, on stderr, ggml_vulkan's `uma` flag. A GPU is integrated by that flag; with no flag
printed for it, by the `is_integrated` heuristic against the RAM.

**The order of the arguments matters.** `--list-devices` lists and exits as soon as it is parsed,
so a verbosity flag after it is never read: on the pinned b12556, `--list-devices --verbose`
prints no `uma` line, `--verbose --list-devices` does (checked on the maintainer's laptop, audit
of Task 8). The fake does the same.

The tests run a fake `llama-server`: a Python script, made executable (a `.cmd` beside it on
Windows), that records its arguments and prints what each test gives it. The probe never raises:
a binary that is missing, cannot run, prints nothing useful, or hangs past the timeout (killed)
gives no GPUs.
"""

import asyncio
import os
import shutil
import signal
import sys
import textwrap
import time
from pathlib import Path

import pytest

from vt_api.adapters import system_probe
from vt_api.adapters.system_probe import LocalSystemProbe
from vt_contracts.local import GpuInfo

WINDOWS = sys.platform == "win32"
REAL_TIMEOUT_S = 20.0

LUNAR_LAKE_DEVICE = "  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n"
LUNAR_LAKE_UMA = (
    "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver)"
    " | uma: 1 | rebar: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared memory: 65536\n"
)
HUGE_MB = 10_000_000
"""More than half of any computer's RAM: the heuristic calls such a GPU integrated."""
TINY_MB = 1024
"""Less than half of any computer's RAM: the heuristic calls such a GPU discrete."""


def fake_llama_server(
    folder: Path,
    *,
    stdout: str = "",
    verbose_stderr: str = "",
    exit_code: int = 0,
    sleep_s: float = 0.0,
    executable: bool = True,
) -> Path:
    """A `llama-server` that prints `stdout`, and `verbose_stderr` on stderr when a verbosity
    flag comes before `--list-devices` (b12556 logs the uma flag at debug level, and lists the
    devices and exits as soon as it parses `--list-devices`). It writes its arguments to
    `argv.txt` and its pid to `pid.txt` beside it."""
    folder.mkdir(parents=True, exist_ok=True)
    body = textwrap.dedent(
        f"""\
        import os
        import sys
        import time
        from pathlib import Path

        here = Path({str(folder)!r})
        (here / "argv.txt").write_text("\\n".join(sys.argv[1:]), encoding="utf-8")
        (here / "pid.txt").write_text(str(os.getpid()), encoding="utf-8")
        args = sys.argv[1:]
        listed_at = args.index("--list-devices") if "--list-devices" in args else len(args)
        verbose = {{"-v", "--verbose", "--log-verbose", "-lv", "--verbosity", "--log-verbosity"}}
        if verbose & set(args[:listed_at]):
            sys.stderr.write({verbose_stderr!r})
            sys.stderr.flush()
        sys.stdout.write({stdout!r})
        sys.stdout.flush()
        time.sleep({sleep_s!r})
        sys.exit({exit_code!r})
        """
    )
    if WINDOWS:
        script = folder / "fake_llama_server.py"
        script.write_text(body, encoding="utf-8")
        binary = folder / "llama-server.cmd"
        binary.write_text(f'@"{sys.executable}" "{script}" %*\r\n', encoding="utf-8")
        return binary
    binary = folder / "llama-server"
    binary.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
    if executable:
        binary.chmod(0o755)
    return binary


@pytest.fixture
def engines(tmp_path: Path) -> Path:
    """Review Focus 1: the app's data folder may hold spaces and accents."""
    return tmp_path / "José Pérez" / "voice tutor" / "engines" / "llama"


async def _gpus(binary: Path) -> list[GpuInfo]:
    async with asyncio.timeout(REAL_TIMEOUT_S):
        return await LocalSystemProbe(binary).gpus()


async def test_system_probe_reads_the_devices_and_the_uma_flag(engines: Path) -> None:
    binary = fake_llama_server(engines, stdout=LUNAR_LAKE_DEVICE, verbose_stderr=LUNAR_LAKE_UMA)

    gpus = await _gpus(binary)

    assert gpus == [
        GpuInfo(name="Intel(R) Graphics (LNL)", total_mb=23699, free_mb=15088, integrated=True)
    ]
    argv = (engines / "argv.txt").read_text(encoding="utf-8").splitlines()
    assert "--list-devices" in argv


async def test_system_probe_asks_for_verbose_before_list_devices(engines: Path) -> None:
    """Else the uma flag is never printed, and a 16 GB discrete card in a 32 GB PC is capped as
    an integrated one by the heuristic (the Task 3→8 ruling's own example)."""
    binary = fake_llama_server(engines, stdout=LUNAR_LAKE_DEVICE, verbose_stderr=LUNAR_LAKE_UMA)

    await _gpus(binary)

    argv = (engines / "argv.txt").read_text(encoding="utf-8").splitlines()
    verbose = [a for a in argv if a in ("-v", "--verbose", "--log-verbose", "-lv", "--verbosity")]
    assert verbose, argv
    assert argv.index(verbose[0]) < argv.index("--list-devices"), argv


def _device(index: int, name: str, total_mb: int, free_mb: int) -> str:
    return f"  Vulkan{index}: {name} ({total_mb} MiB, {free_mb} MiB free)\n"


def _uma(index: int, name: str, uma: int) -> str:
    return (
        f"0.00.055.654 D ggml_vulkan: {index} = {name} (Mesa driver) | uma: {uma} | rebar: 1"
        " | fp16: 1\n"
    )


@pytest.mark.parametrize(
    ("total_mb", "uma_line", "integrated"),
    [
        pytest.param(TINY_MB, _uma(0, "GPU", 1), True, id="uma: 1 beats a small total"),
        pytest.param(HUGE_MB, _uma(0, "GPU", 0), False, id="uma: 0 beats a large total"),
        pytest.param(HUGE_MB, "", True, id="no flag: the heuristic says integrated"),
        pytest.param(TINY_MB, "", False, id="no flag: the heuristic says discrete"),
    ],
)
async def test_system_probe_the_uma_flag_wins_over_the_heuristic(
    engines: Path, total_mb: int, uma_line: str, integrated: bool
) -> None:
    binary = fake_llama_server(
        engines, stdout=_device(0, "GPU", total_mb, 512), verbose_stderr=uma_line
    )

    gpus = await _gpus(binary)

    assert [gpu.integrated for gpu in gpus] == [integrated]


async def test_system_probe_matches_each_flag_to_its_device(engines: Path) -> None:
    """Two GPUs, a flag for the second only: the first falls back to the heuristic."""
    binary = fake_llama_server(
        engines,
        stdout="Available devices:\n"
        + _device(0, "NVIDIA GeForce RTX 4070", TINY_MB, 900)
        + _device(1, "AMD Radeon(TM) 780M Graphics", TINY_MB, 800),
        verbose_stderr=_uma(1, "AMD Radeon(TM) 780M Graphics", 1),
    )

    gpus = await _gpus(binary)

    assert [(gpu.name, gpu.integrated) for gpu in gpus] == [
        ("NVIDIA GeForce RTX 4070", False),
        ("AMD Radeon(TM) 780M Graphics", True),
    ]


async def test_system_probe_without_gpus(engines: Path) -> None:
    binary = fake_llama_server(engines, stdout="Available devices:\n")

    assert await _gpus(binary) == []


async def test_system_probe_with_a_missing_binary_gives_no_gpus(engines: Path) -> None:
    assert await _gpus(engines / "llama-server") == []


@pytest.mark.skipif(WINDOWS, reason="the exec bit is a POSIX thing")
async def test_system_probe_with_a_binary_that_cannot_run_gives_no_gpus(engines: Path) -> None:
    """Review Focus 2: a lost exec bit (or an antivirus quarantine)."""
    binary = fake_llama_server(engines, stdout=LUNAR_LAKE_DEVICE, executable=False)

    assert await _gpus(binary) == []


async def test_system_probe_with_a_binary_that_fails_gives_no_gpus(engines: Path) -> None:
    binary = fake_llama_server(
        engines, stdout="error while loading shared libraries: libgomp.so.1\n", exit_code=127
    )

    assert await _gpus(binary) == []


async def test_system_probe_cuts_a_binary_that_hangs(
    engines: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`--list-devices` gets 10 s. Past that the probe gives no GPUs, and the process is killed:
    nothing the api starts outlives it (anti-goal)."""
    assert system_probe.LIST_DEVICES_TIMEOUT_S == 10
    monkeypatch.setattr(system_probe, "LIST_DEVICES_TIMEOUT_S", 1.0)
    binary = fake_llama_server(engines, stdout=LUNAR_LAKE_DEVICE, sleep_s=60)
    started = time.monotonic()

    gpus = await _gpus(binary)

    assert gpus == []
    assert time.monotonic() - started < 8
    if not WINDOWS:  # the .cmd's python is not the process the probe started
        pid = int((engines / "pid.txt").read_text(encoding="utf-8"))
        for _ in range(100):
            if not _alive(pid):
                break
            await asyncio.sleep(0.05)
        else:
            os.kill(pid, signal.SIGKILL)  # not left behind by this test run
            pytest.fail(f"the hung llama-server ({pid}) still runs")


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    status = Path(f"/proc/{pid}/status")
    try:  # a zombie (killed, not yet reaped by its parent) is gone for our purpose
        return "\nState:\tZ" not in status.read_text(encoding="utf-8")
    except OSError:
        return False


def test_system_probe_ram(engines: Path) -> None:
    total, available = LocalSystemProbe(engines / "llama-server").ram_mb()

    assert total > 0
    assert 0 < available <= total
    meminfo = Path("/proc/meminfo")
    if sys.platform == "linux" and meminfo.exists():
        fields = dict(
            line.split(":", 1) for line in meminfo.read_text(encoding="utf-8").splitlines()
        )
        total_kib = int(fields["MemTotal"].split()[0])
        assert abs(total - total_kib / 1024) <= 1


def test_system_probe_disk(tmp_path: Path) -> None:
    models = tmp_path / "models"
    models.mkdir()

    free_mb = LocalSystemProbe(tmp_path / "llama-server").disk_free_mb(models)

    free = shutil.disk_usage(models).free
    assert free_mb > 0
    slack = 256  # other programs write meanwhile; MB or MiB both pass
    assert free // 2**20 - slack <= free_mb <= free // 10**6 + slack
