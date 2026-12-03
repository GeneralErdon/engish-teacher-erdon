"""The rules of the engines that local mode runs (spec: "The api: local mode"): how they are
started, restarted and given up, and how the GPUs they report are read. Pure: no I/O.

- **The router:** `llama-server` in router mode. It serves the tutor's voice (Kokoro) and the
  local chat models listed in a preset file, loading them on demand.
- **Recognition:** `whisper-server`.
"""

import re
from collections import deque
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

type EngineName = Literal["recognition", "router"]
type EngineState = Literal["stopped", "starting", "running", "failed"]

BACKOFF_S: tuple[float, ...] = (1, 2, 4, 8, 16, 30)
"""The wait before each restart of a crashed engine, then 30 s for every later one."""
GIVE_UP_FAILURES = 5
GIVE_UP_WINDOW_S = 600.0
"""An engine that fails `GIVE_UP_FAILURES` times within this window is given up."""
START_TIMEOUT_S = 120.0
"""How long a started engine may take to answer its health check (it may load a model)."""


def backoff_s(failures: int) -> float:
    """The wait before the restart that follows the `failures`-th failure in a row."""
    return BACKOFF_S[min(max(failures, 1), len(BACKOFF_S)) - 1]


@dataclass(slots=True)
class FailureWindow:
    """The failures of the last ten minutes."""

    _times: deque[float] = field(default_factory=deque)

    def record(self, now: float) -> None:
        self._times.append(now)

    def given_up(self, now: float) -> bool:
        while self._times and now - self._times[0] > GIVE_UP_WINDOW_S:
            self._times.popleft()
        return len(self._times) >= GIVE_UP_FAILURES

    def reset(self) -> None:
        self._times.clear()


def executable(engines_dir: Path, engine: Literal["llama", "whisper"], *, windows: bool) -> Path:
    """Each engine in its own folder: the two copies of `ggml` share file names, not versions."""
    return engines_dir / engine / f"{engine}-server{'.exe' if windows else ''}"


# ---------------------------------------------------------------- the router's preset


@dataclass(frozen=True, slots=True)
class RouterModel:
    alias: str
    """The model's name in requests (`"model": "kokoro"`)."""
    model: Path
    mmproj: Path | None = None
    ctx_size: int | None = None


class PresetPathError(ValueError):
    """A value the preset file cannot hold: llama.cpp reads a value up to `;`, `#` or the end
    of the line, with no quoting or escaping."""


_CUTS_A_VALUE = frozenset(";#\r\n")
_CUTS_A_SECTION = _CUTS_A_VALUE | frozenset("[]:*")
"""Besides cutting the line: `[*]` is llama.cpp's global section, and a `:` in a section name
is rewritten by it."""


def _value(path: Path, alias: str) -> str:
    text = str(path)
    if _CUTS_A_VALUE & set(text):
        raise PresetPathError(
            f"The model file {text!r} ({alias}) is in a folder whose name holds ';', '#' or a line "
            "break, which llama.cpp cannot read. Move the app's data folder to another path."
        )
    return text


def router_preset(models: Sequence[RouterModel]) -> str:
    """`llama-server --models-preset` (llama.cpp `common/preset.cpp`): a section per alias.
    Paths are written as they are: spaces, accents and backslashes need no escaping."""
    lines = ["version = 1"]
    seen: set[str] = set()
    for model in models:
        alias = model.alias
        # llama.cpp trims a leading blank from a section name: requests would not find it.
        if not alias.strip() or alias[0] in " \t" or _CUTS_A_SECTION & set(alias) or alias in seen:
            raise PresetPathError(f"The router cannot serve a model named {alias!r}.")
        seen.add(alias)
        lines += ["", f"[{alias}]", f"model = {_value(model.model, alias)}"]
        if model.mmproj is not None:
            lines.append(f"mmproj = {_value(model.mmproj, alias)}")
        if model.ctx_size is not None:
            lines.append(f"ctx-size = {model.ctx_size}")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- command lines


def llama_argv(binary: Path, *, port: int, preset: Path, models_max: int = 2) -> list[str]:
    """The router. Its key is not here but in its environment (`llama_env`): the model
    instances it starts inherit the environment, not its arguments."""
    return [
        str(binary),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--models-preset",
        str(preset),
        "--models-max",
        str(models_max),
    ]


def llama_env(api_key: str) -> dict[str, str]:
    return {"LLAMA_API_KEY": api_key}


def whisper_argv(binary: Path, *, port: int, model: Path) -> list[str]:
    """`whisper-server` with the routes the recognition adapter uses (it has no key option)."""
    return [
        str(binary),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--request-path",
        "/v1",
        "--inference-path",
        "/audio/transcriptions",
        "-m",
        str(model),
    ]


# ---------------------------------------------------------------- the GPUs


@dataclass(frozen=True, slots=True)
class GpuDevice:
    name: str
    total_mb: int
    free_mb: int
    device_id: str = field(default="", compare=False)
    """llama.cpp's name for it (`Vulkan0`): `parse_uma` keys its flags by it."""


_DEVICE = re.compile(
    r"\s*(?P<id>[A-Za-z][A-Za-z_-]*\d+): (?P<name>.+) "
    r"\((?P<total>\d+) MiB, (?P<free>\d+) MiB free\)\s*"
)
_UMA = re.compile(r"ggml_vulkan: (?P<index>\d+) = .*\| uma: (?P<uma>[01]) \|")


def parse_devices(text: str) -> list[GpuDevice]:
    """The devices of `llama-server --list-devices`: lines `  Vulkan0: <name> (<total> MiB,
    <free> MiB free)`. Every other line is skipped."""
    return [
        GpuDevice(match["name"], int(match["total"]), int(match["free"]), match["id"])
        for line in text.splitlines()
        if (match := _DEVICE.fullmatch(line))
    ]


def parse_uma(text: str) -> dict[str, bool]:
    """ggml's `uma` flag per Vulkan device, from `llama-server --list-devices --verbose`:
    `ggml_vulkan: 0 = <name> (<driver>) | uma: 1 | …` gives `{"Vulkan0": True}`."""
    return {
        f"Vulkan{match['index']}": match["uma"] == "1"
        for line in text.splitlines()
        if (match := _UMA.search(line))
    }


def is_integrated(device: GpuDevice, ram_total_mb: int) -> bool:
    """A GPU that reports half the system's memory or more shares it (Intel Lunar Lake: 23699
    MiB of 32 GB)."""
    return device.total_mb * 2 >= ram_total_mb
