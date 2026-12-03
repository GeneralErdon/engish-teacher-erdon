r"""The engine rules (spec: "The process tree", "The api: local mode", "The hardware report";
plan Task 3, as amended by the Task 1 rulings in the ledger): restart backoff and giving up, the
engines' file names, their command lines, the router's preset file and the GPU list.

Review Focus 1: a learner's folder with spaces and accents (`C:\Users\José Pérez\…`) reaches
every engine as it is. argv is a list, never a shell string, and the preset holds raw paths
(llama.cpp's preset format has no quotes and no escapes: it refuses what it cannot hold)."""

import inspect
import re
from pathlib import Path
from typing import Literal, get_args

import pytest

from vt_api.domain.engines import (
    BACKOFF_S,
    GIVE_UP_FAILURES,
    GIVE_UP_WINDOW_S,
    START_TIMEOUT_S,
    EngineName,
    EngineState,
    FailureWindow,
    GpuDevice,
    PresetPathError,
    RouterModel,
    backoff_s,
    executable,
    is_integrated,
    llama_argv,
    llama_env,
    parse_devices,
    router_preset,
    whisper_argv,
)

WINDOWS_DATA = r"C:\Users\José Pérez\AppData\Roaming\voice-tutor"
LINUX_DATA = "/home/josé pérez/.local/share/voice-tutor"


def _windows(*parts: str) -> Path:
    r"""A path under a Windows learner's data folder, as the api gets it there. On Linux the
    same text is one odd file name; either way its `str` must reach the engine unchanged."""
    return Path("\\".join((WINDOWS_DATA, *parts)))


def _linux(*parts: str) -> Path:
    return Path(LINUX_DATA, *parts)


KOKORO = RouterModel(
    alias="kokoro",
    model=_windows(
        "models", "models--ggml-org--Kokoro-82M-GGUF", "snapshots", "0a1b", "Kokoro-82M-F32.gguf"
    ),
    mmproj=_windows(
        "models",
        "models--ggml-org--Kokoro-82M-GGUF",
        "snapshots",
        "0a1b",
        "mmproj-Kokoro-82M-F16.gguf",
    ),
)
CHAT = RouterModel(
    alias="chat-medium",
    model=_linux(
        "models",
        "models--ggml-org--gemma-3-4b-it-GGUF",
        "snapshots",
        "9f8e",
        "gemma-3-4b-it-Q4_K_M.gguf",
    ),
    ctx_size=8192,
)


# ---------------------------------------------------------------- names and numbers


def test_engine_names_and_states() -> None:
    """Two engines: the router (Kokoro and the local chat models) and recognition. The voice
    fallback is not built: the Task 1 contract showed the router serves Kokoro."""
    assert get_args(EngineName.__value__) == ("recognition", "router")
    assert get_args(EngineState.__value__) == ("stopped", "starting", "running", "failed")


def test_lifecycle_numbers() -> None:
    """Plan, Global Constraints: restarts back off 1, 2, 4, 8, 16, 30 s, and are given up after
    5 failures in 10 minutes. A start may take 2 minutes (a model loads)."""
    assert list(BACKOFF_S) == [1, 2, 4, 8, 16, 30]
    assert GIVE_UP_FAILURES == 5
    assert GIVE_UP_WINDOW_S == 600
    assert START_TIMEOUT_S == 120


# ---------------------------------------------------------------- backoff and giving up


def test_backoff_sequence() -> None:
    assert [backoff_s(n) for n in range(1, 8)] == [1, 2, 4, 8, 16, 30, 30]
    assert backoff_s(1000) == 30


@pytest.mark.parametrize("failures", [0, -1])
def test_backoff_before_any_failure_is_the_first_step(failures: int) -> None:
    assert backoff_s(failures) == 1


def _window(*times: float) -> FailureWindow:
    window = FailureWindow()
    for now in times:
        window.record(now)
    return window


def test_failure_window_gives_up_after_five_in_ten_minutes() -> None:
    window = FailureWindow()
    for now in (0, 60, 120, 180):
        window.record(now)
        assert not window.given_up(now)

    window.record(240)

    assert window.given_up(240)
    assert window.given_up(300)


def test_failure_window_needs_the_five_within_ten_minutes() -> None:
    window = _window(0, 150, 300, 450, 601)

    assert not window.given_up(601)  # the first one is more than 10 minutes old

    window.record(610)
    assert window.given_up(610)  # 150 … 610: five within 10 minutes


def test_failure_window_forgets_failures_older_than_ten_minutes() -> None:
    window = _window(0, 60, 120, 180, 240)

    assert not window.given_up(700)  # 0 and 60 are more than 10 minutes old by then
    assert not window.given_up(10_000)


def test_failure_window_reset_starts_over() -> None:
    window = _window(0, 60, 120, 180, 240)

    window.reset()

    assert not window.given_up(240)
    for now in (250, 260, 270, 280):
        window.record(now)
    assert not window.given_up(280)  # four since the reset
    window.record(290)
    assert window.given_up(290)


# ---------------------------------------------------------------- binaries


@pytest.mark.parametrize(
    ("engine", "windows", "expected"),
    [
        ("llama", False, ("llama", "llama-server")),
        ("whisper", False, ("whisper", "whisper-server")),
        ("llama", True, ("llama", "llama-server.exe")),
        ("whisper", True, ("whisper", "whisper-server.exe")),
    ],
)
def test_executable_names(
    engine: Literal["llama", "whisper"],
    windows: bool,
    expected: tuple[str, str],
    tmp_path: Path,
) -> None:
    """Each engine in its own folder: the two `ggml` copies share file names, not versions."""
    engines_dir = tmp_path / "José Pérez" / "voice tutor" / "engines"

    assert executable(engines_dir, engine, windows=windows) == engines_dir.joinpath(*expected)


# ---------------------------------------------------------------- the router's preset


type Sections = dict[str, dict[str, str]]


def _read_preset(text: str) -> tuple[dict[str, str], Sections]:
    """Reads a preset as llama.cpp does (b12556, `common/preset.cpp`), returning the keys
    before the first section and each section's keys:
    - a line is `[name]`, `key = value`, a comment (`;` or `#` first) or blank;
    - a section name is anything but `]`;
    - a key is `[A-Za-z_][A-Za-z0-9_.-]*`;
    - a value is the raw text after `=` up to a `;` or `#` (a comment starts there, even inside
      a word) or the end of the line, without the blanks around it. No quotes, no escapes.

    Stricter than llama.cpp in one way: a section or a key written twice is an error here."""
    first: dict[str, str] = {}
    sections: Sections = {}
    current = first
    for line in re.split(r"\r\n|\n|\r", text):
        if re.fullmatch(r"[ \t]*(?:[;#].*)?", line):
            continue
        if header := re.fullmatch(r"\[[ \t]*([^\]]*)[ \t]*\][ \t]*(?:[;#].*)?", line):
            name = header[1]
            assert name not in sections, f"section {name!r} written twice"
            current = sections[name] = {}
            continue
        pair = re.fullmatch(
            r"([A-Za-z_][A-Za-z0-9_.-]*)[ \t]*=[ \t]*([^;#]*?)[ \t]*(?:[;#].*)?", line
        )
        assert pair, f"llama.cpp cannot read the line {line!r}"
        key, value = pair[1], pair[2]
        assert key not in current, f"{key!r} written twice"
        current[key] = value
    return first, sections


def test_read_preset_reads_as_llama_cpp_does() -> None:
    """The reader above, on the format's corners: what it gets wrong, the tests below would
    get wrong too."""
    first, sections = _read_preset(
        "version = 1\n"
        "; a comment\n"
        "\n"
        "[a b]\r\n"
        "model =   /x y/z.gguf   \n"
        "mmproj=/p;comment\r"
        "ctx-size = 8 # comment\n"
    )

    assert first == {"version": "1"}
    assert sections == {"a b": {"model": "/x y/z.gguf", "mmproj": "/p", "ctx-size": "8"}}


def test_router_preset_sections() -> None:
    text = router_preset([KOKORO, CHAT])

    assert text.splitlines()[0] == "version = 1"
    first, sections = _read_preset(text)
    assert first == {"version": "1"}
    assert list(sections) == ["kokoro", "chat-medium"]
    assert sections["kokoro"] == {"model": str(KOKORO.model), "mmproj": str(KOKORO.mmproj)}
    assert sections["chat-medium"] == {"model": str(CHAT.model), "ctx-size": "8192"}
    assert "José Pérez" in text  # as it is: no escapes, no quotes
    assert "josé pérez" in text


@pytest.mark.parametrize(
    "path",
    [
        pytest.param(_windows("models", "a model.gguf"), id="backslashes and spaces"),
        pytest.param(Path("/home/seán o'brien/models/chat.gguf"), id="apostrophe"),
        pytest.param(Path(r"C:\Program Files (x86)\voice-tutor\chat.gguf"), id="parentheses"),
        pytest.param(Path("/home/learner/notes [old] = 100% & more!/chat.gguf"), id="symbols"),
        pytest.param(Path("/home/田中 太郎/Модели/chat.gguf"), id="other scripts"),
        pytest.param(Path('/home/learner/"quoted"/chat.gguf'), id="double quotes"),
    ],
)
def test_router_preset_keeps_paths_as_they_are(path: Path) -> None:
    """Review Focus 1: whatever a folder may be called, short of what the format cannot hold."""
    _, sections = _read_preset(router_preset([RouterModel(alias="chat-small", model=path)]))

    assert sections == {"chat-small": {"model": str(path)}}


def test_router_preset_without_models() -> None:
    first, sections = _read_preset(router_preset([]))

    assert first == {"version": "1"}
    assert sections == {}


@pytest.mark.parametrize(
    "character",
    [
        pytest.param(";", id="semicolon"),
        pytest.param("#", id="hash"),
        pytest.param("\r", id="CR"),
        pytest.param("\n", id="LF"),
    ],
)
@pytest.mark.parametrize("field", ["model", "mmproj"])
def test_router_preset_refuses_paths_it_cannot_hold(character: str, field: str) -> None:
    """Task 1 ruling: `;` and `#` start a comment anywhere in a value, and a line break ends
    it, so such a path would reach llama.cpp cut short. Refuse it, naming it, rather than have
    the router load something else or nothing."""
    path = _linux(f"data{character}folder", "models", "the-model.gguf")
    model = (
        RouterModel(alias="kokoro", model=path, mmproj=KOKORO.mmproj)
        if field == "model"
        else RouterModel(alias="kokoro", model=KOKORO.model, mmproj=path)
    )

    with pytest.raises(PresetPathError) as refused:
        router_preset([CHAT, model])

    assert "the-model.gguf" in str(refused.value)


@pytest.mark.parametrize(
    "alias",
    [
        pytest.param("", id="empty"),
        pytest.param("chat]medium", id="closing bracket"),
        pytest.param("chat\nmedium", id="LF"),
        pytest.param("chat\rmedium", id="CR"),
        pytest.param("chat;medium", id="semicolon"),
        pytest.param("chat#medium", id="hash"),
        pytest.param("chat[medium", id="opening bracket"),
        pytest.param("*", id="the global section"),
        pytest.param("chat*", id="star"),
        pytest.param("gemma-3-4b-it:Q4_K_M", id="colon (its tag is rewritten)"),
        pytest.param("   ", id="blank"),
        pytest.param(" chat-medium", id="leading space"),
        pytest.param("\tchat-medium", id="leading tab"),
    ],
)
def test_router_preset_refuses_aliases_it_cannot_hold(alias: str) -> None:
    """Besides cutting the line: `[*]` is llama.cpp's global section, a tag after `:` is
    rewritten, and blanks after `[` are dropped (b12556 serves `[ lead]` as `lead`), so a
    request for the alias would find no model."""
    with pytest.raises(PresetPathError):
        router_preset([KOKORO, RouterModel(alias=alias, model=CHAT.model)])


def test_router_preset_refuses_an_alias_twice() -> None:
    """llama.cpp would merge the two sections into one model."""
    with pytest.raises(PresetPathError):
        router_preset([KOKORO, CHAT, RouterModel(alias=CHAT.alias, model=KOKORO.model)])


@pytest.mark.parametrize(
    "alias",
    [
        "chat-medium",
        "gemma-3-4b-it",
        "ggml-org/gemma-3-4b-it-GGUF",
        "Qwen2.5_7B.instruct",
        "voz española",
        "default",  # an ordinary name to b12556 (`[default]` is served as `default`)
    ],
)
def test_router_preset_keeps_ordinary_aliases(alias: str) -> None:
    _, sections = _read_preset(router_preset([KOKORO, RouterModel(alias=alias, model=CHAT.model)]))

    assert list(sections) == ["kokoro", alias]


def test_preset_path_error_is_a_value_error() -> None:
    assert issubclass(PresetPathError, ValueError)


# ---------------------------------------------------------------- command lines


ARGV_FOLDERS = [
    pytest.param(
        _windows("engines", "llama", "llama-server.exe"),
        _windows("run", "models.ini"),
        id="Windows",
    ),
    pytest.param(
        Path("/opt/voice tutor/engines/llama/llama-server"),
        _linux("run", "models.ini"),
        id="Linux",
    ),
]


@pytest.mark.parametrize(("binary", "preset"), ARGV_FOLDERS)
def test_llama_argv(binary: Path, preset: Path) -> None:
    """Review Focus 1: a path with spaces stays one element (nothing is joined into a shell
    string). Loopback only."""
    argv = llama_argv(binary, port=41234, preset=preset)

    assert argv == [
        str(binary),
        "--host",
        "127.0.0.1",
        "--port",
        "41234",
        "--models-preset",
        str(preset),
        "--models-max",
        "2",
    ]


def test_llama_argv_sets_how_many_models_stay_loaded() -> None:
    argv = llama_argv(Path("/e/llama-server"), port=1, preset=Path("/r/models.ini"), models_max=1)

    assert argv[-2:] == ["--models-max", "1"]


def test_llama_argv_never_holds_the_key() -> None:
    """Task 1 ruling: with `--api-key` the router's children listen without a key, and any
    local user can read a command line (`/proc/<pid>/cmdline`). The key goes in the
    environment (`llama_env`), which the router's children inherit."""
    argv = llama_argv(Path("/e/llama-server"), port=1, preset=Path("/r/models.ini"))

    assert not [arg for arg in argv if "api-key" in arg or "api_key" in arg]
    assert "api_key" not in inspect.signature(llama_argv).parameters


def test_llama_env() -> None:
    assert llama_env("per-launch key") == {"LLAMA_API_KEY": "per-launch key"}


@pytest.mark.parametrize(
    "model",
    [
        pytest.param(_windows("models", "ggml-small.en-q8_0.bin"), id="Windows"),
        pytest.param(_linux("models", "ggml-small.en-q8_0.bin"), id="Linux"),
    ],
)
def test_whisper_argv(model: Path) -> None:
    """The routes the api already uses. No key: whisper-server v1.9.5 has no such option
    (Task 1 ruling); it listens on loopback, on a random port."""
    binary = Path("/opt/voice tutor/engines/whisper/whisper-server")

    argv = whisper_argv(binary, port=41235, model=model)

    assert argv == [
        str(binary),
        "--host",
        "127.0.0.1",
        "--port",
        "41235",
        "--request-path",
        "/v1",
        "--inference-path",
        "/audio/transcriptions",
        "-m",
        str(model),
    ]


# ---------------------------------------------------------------- the GPUs


LUNAR_LAKE = GpuDevice(name="Intel(R) Graphics (LNL)", total_mb=23699, free_mb=15088)
# `llama-server --list-devices` on the maintainer's laptop, pinned b12556.
LUNAR_LAKE_OUTPUT = (
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n"
)


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        pytest.param(LUNAR_LAKE_OUTPUT, [LUNAR_LAKE], id="Lunar Lake"),
        pytest.param(
            "load_backend: loaded RPC backend from /opt/voice tutor/engines/llama/libggml-rpc.so\n"
            "ggml_vulkan: Found 1 Vulkan devices:\n"
            "ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver)"
            " | uma: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared memory: 65536\n"
            "load_backend: loaded Vulkan backend from"
            " /opt/voice tutor/engines/llama/libggml-vulkan.so\n" + LUNAR_LAKE_OUTPUT,
            [LUNAR_LAKE],
            id="with the backends' log lines",
        ),
        pytest.param(
            LUNAR_LAKE_OUTPUT.replace("\n", "\r\n"), [LUNAR_LAKE], id="Windows line endings"
        ),
        pytest.param("Available devices:\n  (none)\n", [], id="none"),
        pytest.param("", [], id="no output"),
        pytest.param(
            "Available devices:\n"
            "  Vulkan0: NVIDIA GeForce RTX 4070 Laptop GPU (8188 MiB, 7800 MiB free)\n"
            "  Vulkan1: AMD Radeon(TM) 780M Graphics (16384 MiB, 15000 MiB free)\n",
            [
                GpuDevice(name="NVIDIA GeForce RTX 4070 Laptop GPU", total_mb=8188, free_mb=7800),
                GpuDevice(name="AMD Radeon(TM) 780M Graphics", total_mb=16384, free_mb=15000),
            ],
            id="two GPUs",
        ),
        pytest.param(
            "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11000 MiB free)\n",
            [GpuDevice(name="NVIDIA GeForce RTX 3060", total_mb=12288, free_mb=11000)],
            id="another backend",
        ),
    ],
)
def test_parse_devices(text: str, expected: list[GpuDevice]) -> None:
    assert parse_devices(text) == expected


@pytest.mark.parametrize(
    "garbage",
    [
        "  Vulkan1: Broken GPU (lots MiB, 10 MiB free)",
        "  Vulkan1: Broken GPU (8192 MiB)",
        "  Vulkan1 Broken GPU (8192 MiB, 10 MiB free)",
        "  Vulkan: Broken GPU (8192 MiB, 10 MiB free)",
        "  Vulkan1: Broken GPU 8192 MiB, 10 MiB free",
        "ggml_vulkan: Found 2 Vulkan devices:",
    ],
)
def test_parse_devices_skips_malformed_lines(garbage: str) -> None:
    text = LUNAR_LAKE_OUTPUT.replace("\n", f"\n{garbage}\n", 1)

    assert parse_devices(text) == [LUNAR_LAKE]


@pytest.mark.parametrize(
    ("total_mb", "ram_total_mb", "integrated"),
    [
        pytest.param(23699, 31599, True, id="the maintainer's Lunar Lake"),
        pytest.param(23699, 32768, True, id="Lunar Lake, 32 GiB"),
        pytest.param(8192, 32768, False, id="a discrete 8 GiB card"),
        pytest.param(12288, 16384, True, id="most of the RAM"),
        pytest.param(16384, 32768, True, id="exactly half"),
        pytest.param(16383, 32768, False, id="just under half"),
    ],
)
def test_is_integrated(total_mb: int, ram_total_mb: int, integrated: bool) -> None:
    """A GPU that reports half the system's memory or more shares it."""
    device = GpuDevice(name="GPU", total_mb=total_mb, free_mb=1024)

    assert is_integrated(device, ram_total_mb) is integrated
