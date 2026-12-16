"""Record `local_domain.json`: local mode's pure rules in the Python api
(`vt_api.domain.{engines,local_models,recommend}`), for `services/api/tests/local_domain.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_local_domain.py

Only output an engine or the app reads is recorded (scope amendment, 2026-12-11): the router's
preset file and its two refusals, the engines' command lines, the GPUs read from
`llama-server --verbose --list-devices`, and the recommendation the first-run screen shows. Also
the numbers that time restarts and give engines up, and the local chat models.

The sections:
- `constants`: the restart and start numbers, `MARGIN_MB`, `LOCAL_CHAT` (each entry's `key`
  written as `slug`: gitleaks takes `"key": "<text>"` for a credential) and
  `chat_single_file_repos()`, sorted.
- `backoff_s`: `[failures, seconds]`.
- `failure_window`: scripts of `record`, `given_up` (with its answer) and `reset` on one
  `FailureWindow`. Times only grow, as the engines' clock does.
- `router_preset`: lists of models, and the preset text (`ok`) or `PresetPathError`'s message
  (`error`). Paths are given as `str(path)`: each input is already what `str(PurePosixPath(...))`
  makes of it, so Rust's `PathBuf::from` holds the same text (the recorder checks it). The paths
  hold spaces, accents, backslashes, quotes, other scripts, line breaks `str.splitlines()` knows
  but the preset does not refuse, and each refused character, in the model and in the `mmproj`;
  the aliases hold every refused shape, and blanks Python's `str.strip()` removes that Rust's
  `trim` does not (U+001C to U+001F).
- `llama_argv`, `whisper_argv`: the inputs and the command line.
- `parse_devices`, `parse_uma`: texts and what each finds (every device field, `device_id`
  included). The first texts are the pinned b12556's own output on the maintainer's laptop
  (`--verbose --list-devices`, recorded 2026-12-11; the engines folder renamed
  `/opt/voice tutor/engines/llama`), as Task 5's probe joins it (stdout, `"\\n"`, stderr) and as
  Python's merged stream had it. The rest are Python's test cases and lines around the regexes'
  edges: Python's `\\s` (Unicode spaces and U+001C to U+001F), the line breaks of
  `str.splitlines()`, a greedy name, leading zeros and `i64::MAX`. Digits are ASCII only, and no
  number exceeds `i64` (rulings: Rust skips such a line, where Python reads it).
- `is_integrated`: `total_mb`, `ram_total_mb` and the answer, with doubles past `i64::MAX`.
- `recommend`: GPUs (with `integrated` decided), the tiers by key (`slug`), and the answer.
- `probe`: a listing and the RAM, read as the probe reads them (each device's `uma` flag, else
  `is_integrated`), the GPUs and the recommendation: no GPU, the Lunar Lake laptop (an
  integrated 23,699 MiB GPU in 32 GB), and a 16 GB discrete card.
"""

import json
from pathlib import Path, PurePosixPath
from typing import Any

from vt_api.domain.engines import (
    BACKOFF_S,
    GIVE_UP_FAILURES,
    GIVE_UP_WINDOW_S,
    START_TIMEOUT_S,
    FailureWindow,
    GpuDevice,
    PresetPathError,
    RouterModel,
    backoff_s,
    is_integrated,
    llama_argv,
    parse_devices,
    parse_uma,
    router_preset,
    whisper_argv,
)
from vt_api.domain.local_models import (
    LOCAL_CHAT,
    MARGIN_MB,
    LocalChatEntry,
    chat_single_file_repos,
    local_chat_entry,
)
from vt_api.domain.recommend import recommend
from vt_contracts.local import GpuInfo

OUTPUT = Path(__file__).with_name("local_domain.json")

I64_MAX = 2**63 - 1
U32_MAX = 2**32 - 1

# ---------------------------------------------------------------- the pinned engine's output

ENGINES = "/opt/voice tutor/engines/llama"
B12556_STDOUT = (
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 11301 MiB free)\n"
)
B12556_STDERR = (
    f"0.00.030.786 I load_backend: loaded RPC backend from {ENGINES}/libggml-rpc.so\n"
    "0.01.428.490 D ggml_vulkan: Found 1 Vulkan devices:\n"
    "0.01.430.418 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver)"
    " | uma: 1 | rebar: 1 | fp16: 1 | bf16: 1 | fp4: 0 | warp size: 32 | shared memory: 49152"
    " | int dot: 1 | matrix cores: KHR_coopmat\n"
    f"0.01.430.450 I load_backend: loaded Vulkan backend from {ENGINES}/libggml-vulkan.so\n"
    f"0.01.585.326 I load_backend: loaded CPU backend from {ENGINES}/libggml-cpu-alderlake.so\n"
)
B12556 = B12556_STDOUT + "\n" + B12556_STDERR
"""As Task 5's probe reads it: stdout, a line break, stderr."""
B12556_MERGED = B12556_STDERR + B12556_STDOUT
"""As Python's probe read it: stderr merged into stdout, the backends' log first."""

# `test_domain_engines.py` and `test_domain_uma.py`.
LUNAR_LAKE_OUTPUT = (
    "Available devices:\n  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free)\n"
)
LUNAR_LAKE_UMA = (
    "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) (Intel open-source Mesa driver)"
    " | uma: 1 | rebar: 1 | fp16: 1 | bf16: 0 | warp size: 32 | shared memory: 65536"
    " | int dot: 1 | matrix cores: none"
)
VERBOSE_OUTPUT = (
    "0.00.000.912 I build: 12556 (4b1d3e7f) with cc (GCC) for x86_64-linux-gnu\n"
    "0.00.012.307 I load_backend: loaded RPC backend from /opt/voice tutor/llama/libggml-rpc.so\n"
    "0.00.055.103 I ggml_vulkan: Found 1 Vulkan devices:\n"
    f"{LUNAR_LAKE_UMA}\n"
    "0.00.061.004 I load_backend: loaded Vulkan backend from"
    " /opt/voice tutor/llama/libggml-vulkan.so\n" + LUNAR_LAKE_OUTPUT
)
TWO_GPUS = (
    "Available devices:\n"
    "  Vulkan0: NVIDIA GeForce RTX 4070 Laptop GPU (8188 MiB, 7800 MiB free)\n"
    "  Vulkan1: AMD Radeon(TM) 780M Graphics (16384 MiB, 15000 MiB free)\n"
)
CUDA = "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB, 11000 MiB free)\n"

DEVICE = "  Vulkan0: GPU (8192 MiB, 4096 MiB free)"
"""One well-formed device line, for the cases that vary around it."""


def _uma_line(index: int | str, name: str, uma: str, *, stamp: str = "0.00.055.654 D ") -> str:
    return (
        f"{stamp}ggml_vulkan: {index} = {name} (Mesa driver) | uma: {uma} | rebar: 1 | fp16: 1"
        " | warp size: 32"
    )


DEVICE_TEXTS: list[tuple[str, str]] = [
    ("b12556, stdout then stderr", B12556),
    ("b12556, stderr merged first", B12556_MERGED),
    ("b12556, stdout only", B12556_STDOUT),
    ("b12556, stderr only", B12556_STDERR),
    ("Lunar Lake", LUNAR_LAKE_OUTPUT),
    ("the whole verbose output", VERBOSE_OUTPUT),
    ("Windows line endings", LUNAR_LAKE_OUTPUT.replace("\n", "\r\n")),
    ("old Mac line endings", LUNAR_LAKE_OUTPUT.replace("\n", "\r")),
    ("none", "Available devices:\n  (none)\n"),
    ("no output", ""),
    ("two GPUs", TWO_GPUS),
    ("another backend", CUDA),
    ("no final line break", DEVICE),
    # test_parse_devices_skips_malformed_lines
    *[
        (f"malformed: {garbage.strip()}", LUNAR_LAKE_OUTPUT.replace("\n", f"\n{garbage}\n", 1))
        for garbage in [
            "  Vulkan1: Broken GPU (lots MiB, 10 MiB free)",
            "  Vulkan1: Broken GPU (8192 MiB)",
            "  Vulkan1 Broken GPU (8192 MiB, 10 MiB free)",
            "  Vulkan: Broken GPU (8192 MiB, 10 MiB free)",
            "  Vulkan1: Broken GPU 8192 MiB, 10 MiB free",
            "ggml_vulkan: Found 2 Vulkan devices:",
        ]
    ],
    # Python's `\s`: ASCII blanks, Unicode spaces, and U+001C to U+001F (a separator that
    # `str.splitlines()` keeps inside a line is U+001F alone).
    ("no indent", DEVICE.strip()),
    ("a tab indent", "\t" + DEVICE.strip()),
    ("trailing blanks", DEVICE + " \t "),
    ("a no-break space around", "\u00a0" + DEVICE.strip() + "\u00a0"),
    ("an ideographic space around", "\u3000" + DEVICE.strip() + "\u3000"),
    ("an em space and a narrow no-break space", "\u2003" + DEVICE.strip() + "\u202f"),
    ("a unit separator around", "\x1f" + DEVICE + "\x1f"),
    ("an ogham space mark", "\u1680" + DEVICE.strip()),
    ("a zero-width space is no blank", "\u200b" + DEVICE.strip()),
    ("a trailing zero-width space", DEVICE + "\u200b"),
    ("a byte-order mark is no blank", "\ufeff" + DEVICE.strip()),
    ("a Mongolian vowel separator is no blank", "\u180e" + DEVICE.strip()),
    # The line breaks of `str.splitlines()`.
    *[
        (f"devices split by {name}", DEVICE + brk + DEVICE.replace("Vulkan0", "Vulkan1"))
        for name, brk in [
            ("a vertical tab", "\x0b"),
            ("a form feed", "\x0c"),
            ("a file separator", "\x1c"),
            ("a group separator", "\x1d"),
            ("a record separator", "\x1e"),
            ("a next line", "\x85"),
            ("a line separator", "\u2028"),
            ("a paragraph separator", "\u2029"),
            ("a lone CR", "\r"),
        ]
    ],
    ("a name cut by a file separator", "  Vulkan0: A\x1cB (1 MiB, 2 MiB free)"),
    ("a name cut by a line separator", "  Vulkan0: A\u2028B (1 MiB, 2 MiB free)"),
    ("a name cut by a next line", "  Vulkan0: A\x85B (1 MiB, 2 MiB free)"),
    # The id: an ASCII letter, letters, `_` or `-`, then digits, then `: `.
    ("ids of other backends", "  ROCm0: R (1 MiB, 1 MiB free)\n  SYCL12: S (2 MiB, 2 MiB free)"),
    ("an id with _ and -", "  Vk_dev-07: GPU (1 MiB, 1 MiB free)"),
    ("a one-letter id", "  V1: GPU (1 MiB, 1 MiB free)"),
    ("an id of digits only", "  0: GPU (1 MiB, 1 MiB free)"),
    ("an id without digits", "  Metal: GPU (1 MiB, 1 MiB free)"),
    ("an id starting with a digit", "  0Vulkan0: GPU (1 MiB, 1 MiB free)"),
    ("an id starting with _", "  _Vulkan0: GPU (1 MiB, 1 MiB free)"),
    ("an id with letters after its digits", "  Vulkan0a: GPU (1 MiB, 1 MiB free)"),
    ("an id with an accented letter", "  Vülkan0: GPU (1 MiB, 1 MiB free)"),
    ("an RPC id", "  RPC[127.0.0.1:50052]: GPU (1 MiB, 1 MiB free)"),
    ("no space after the colon", "  Vulkan0:GPU (1 MiB, 1 MiB free)"),
    ("two spaces after the colon", "  Vulkan0:  GPU (1 MiB, 1 MiB free)"),
    # The name: `.+`, greedy, up to the last ` (<total> MiB, <free> MiB free)`.
    (
        "a name with parentheses",
        "  Vulkan0: AMD Radeon(TM) 780M (RADV PHOENIX) (1 MiB, 2 MiB free)",
    ),
    ("a name that looks like memory", "  Vulkan0: A (1 MiB, 2 MiB free) (3 MiB, 4 MiB free)"),
    ("a name with a colon", "  Vulkan0: GPU: v2 (1 MiB, 2 MiB free)"),
    ("a name of one space", "  Vulkan0:   (1 MiB, 2 MiB free)"),
    ("a name with a tab", "  Vulkan0: A\tB (1 MiB, 2 MiB free)"),
    ("a name beyond ASCII", "  Vulkan0: Radeon™ Gráficos 显卡 🎮 (1 MiB, 2 MiB free)"),
    ("no name", "  Vulkan0:  (1 MiB, 2 MiB free)"),
    ("no space before the memory", "  Vulkan0: GPU(1 MiB, 2 MiB free)"),
    # The numbers.
    ("leading zeros", "  Vulkan0: GPU (0023699 MiB, 0000 MiB free)"),
    ("zero memory", "  Vulkan0: GPU (0 MiB, 0 MiB free)"),
    ("the largest i64", f"  Vulkan0: GPU ({I64_MAX} MiB, {I64_MAX} MiB free)"),
    ("more free than total", "  Vulkan0: GPU (1024 MiB, 4096 MiB free)"),
    ("a negative number", "  Vulkan0: GPU (-1 MiB, 2 MiB free)"),
    ("a plus sign", "  Vulkan0: GPU (+1 MiB, 2 MiB free)"),
    ("a decimal number", "  Vulkan0: GPU (1.5 MiB, 2 MiB free)"),
    ("a digit separator", "  Vulkan0: GPU (1_024 MiB, 2 MiB free)"),
    ("GiB", "  Vulkan0: GPU (8 GiB, 2 MiB free)"),
    ("two spaces in the memory", "  Vulkan0: GPU (1 MiB,  2 MiB free)"),
    ("text after the memory", DEVICE + " (default)"),
    ("a lower-case mib", "  Vulkan0: GPU (1 mib, 2 mib free)"),
    ("a uma line is no device", LUNAR_LAKE_UMA),
]

UMA_TEXTS: list[tuple[str, str]] = [
    ("b12556, stdout then stderr", B12556),
    ("b12556, stderr merged first", B12556_MERGED),
    ("b12556, stderr only", B12556_STDERR),
    ("b12556, stdout only", B12556_STDOUT),
    ("the laptop's line", LUNAR_LAKE_UMA),
    ("the whole verbose output", VERBOSE_OUTPUT),
    ("Windows line endings", VERBOSE_OUTPUT.replace("\n", "\r\n")),
    ("uma: 0", _uma_line(0, "AMD Radeon RX 7800 XT", "0")),
    ("without the verbose time stamp", _uma_line(0, "Intel(R) Graphics (LNL)", "1", stamp="")),
    (
        "two GPUs, matched by index",
        _uma_line(0, "NVIDIA GeForce RTX 4070 Laptop GPU", "0")
        + "\n"
        + _uma_line(1, "AMD Radeon(TM) 780M Graphics", "1"),
    ),
    ("only the second GPU's line", _uma_line(1, "AMD Radeon(TM) 780M Graphics", "1")),
    ("no uma line (a CUDA or ROCm build)", LUNAR_LAKE_OUTPUT),
    ("no output", ""),
    # test_parse_uma_ignores_anything_else
    *[
        (f"garbage: {garbage}", f"{garbage}\n{LUNAR_LAKE_UMA}\n{garbage}")
        for garbage in [
            "ggml_vulkan: Found 1 Vulkan devices:",
            "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: 2 | fp16: 1",
            "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | uma: yes | fp16: 1",
            "0.00.055.654 D ggml_vulkan: x = Intel(R) Graphics (LNL) | uma: 1 | fp16: 1",
            "0.00.055.654 D ggml_vulkan: 0 = Intel(R) Graphics (LNL) | fp16: 1",
            "uma: 1",
            "  Vulkan0: Intel(R) Graphics (LNL) (23699 MiB, 15088 MiB free) | uma: 1",
        ]
    ],
    # The regex's edges: `ggml_vulkan: <digits> = .*\| uma: [01] \|`, searched in each line.
    (
        "the same index twice: the last line wins",
        _uma_line(0, "A", "1") + "\n" + _uma_line(0, "B", "0"),
    ),
    ("two flags on one line: the last wins", "ggml_vulkan: 0 = A | uma: 0 | B | uma: 1 | C"),
    ("an index with leading zeros", _uma_line("00", "A", "1")),
    ("an index of many digits", _uma_line("123456789012345678901234567890", "A", "1")),
    ("a prefix glued to ggml_vulkan", "xggml_vulkan: 0 = A | uma: 1 |"),
    ("an empty name", "ggml_vulkan: 0 = | uma: 1 |"),
    ("no space before =", "ggml_vulkan: 0= A | uma: 1 |"),
    ("no space after =", "ggml_vulkan: 0 =A | uma: 1 |"),
    ("the flag at the end of the line", "ggml_vulkan: 0 = A | uma: 1 |"),
    ("no bar after the flag", "ggml_vulkan: 0 = A | uma: 1"),
    ("no space before the bar", "ggml_vulkan: 0 = A | uma: 1|"),
    ("a tab before the flag", "ggml_vulkan: 0 = A |\tuma: 1 |"),
    ("upper-case UMA", "ggml_vulkan: 0 = A | UMA: 1 |"),
    ("a flag of two digits", "ggml_vulkan: 0 = A | uma: 10 |"),
    ("a negative index", "ggml_vulkan: -1 = A | uma: 1 |"),
    ("a line cut by a file separator", "ggml_vulkan: 0 = A\x1c| uma: 1 |"),
    ("a line cut by a line separator", "ggml_vulkan: 0 = A\u2028| uma: 1 |"),
    ("a line cut by a vertical tab", "ggml_vulkan: 0 = A\x0b| uma: 1 |"),
    ("a unit separator stays in the line", "ggml_vulkan: 0 = A\x1f| uma: 1 |"),
    ("a name beyond ASCII", "ggml_vulkan: 0 = Gráficos 显卡 🎮 | uma: 1 |"),
    (
        "a 16 GB discrete card",
        _uma_line(0, "AMD Radeon RX 7800 XT", "0") + "\n" + _uma_line(1, "AMD Radeon 780M", "1"),
    ),
]

# ---------------------------------------------------------------- the router's preset

WINDOWS_DATA = r"C:\Users\José Pérez\AppData\Roaming\voice-tutor"
LINUX_DATA = "/home/josé pérez/.local/share/voice-tutor"


def _windows(*parts: str) -> str:
    return "\\".join((WINDOWS_DATA, *parts))


def _linux(*parts: str) -> str:
    return "/".join((LINUX_DATA, *parts))


KOKORO_SNAPSHOT = ("models", "models--ggml-org--Kokoro-82M-GGUF", "snapshots", "0a1b")
KOKORO: dict[str, Any] = {
    "alias": "kokoro",
    "model": _windows(*KOKORO_SNAPSHOT, "Kokoro-82M-F32.gguf"),
    "mmproj": _windows(*KOKORO_SNAPSHOT, "mmproj-Kokoro-82M-F16.gguf"),
    "ctx_size": None,
}
CHAT: dict[str, Any] = {
    "alias": "chat-medium",
    "model": _linux(
        "models",
        "models--ggml-org--gemma-3-4b-it-GGUF",
        "snapshots",
        "9f8e",
        "gemma-3-4b-it-Q4_K_M.gguf",
    ),
    "mmproj": None,
    "ctx_size": 8192,
}


def _model(
    alias: str, model: str, mmproj: str | None = None, ctx: int | None = None
) -> dict[str, Any]:
    return {"alias": alias, "model": model, "mmproj": mmproj, "ctx_size": ctx}


KEPT_PATHS: list[tuple[str, str]] = [
    ("backslashes and spaces", _windows("models", "a model.gguf")),
    ("apostrophe", "/home/seán o'brien/models/chat.gguf"),
    ("parentheses", r"C:\Program Files (x86)\voice-tutor\chat.gguf"),
    ("symbols", "/home/learner/notes [old] = 100% & more!/chat.gguf"),
    ("other scripts", "/home/田中 太郎/Модели/chat.gguf"),
    ("double quotes", '/home/learner/"quoted"/chat.gguf'),
    ("both quotes", '/home/learner/it\'s "here"/chat.gguf'),
    ("an emoji", "/home/learner/🎧 voice/chat.gguf"),
    ("a tab", "/home/learner/a\tb/chat.gguf"),
    ("a UNC path", r"\\server\share\José\chat.gguf"),
    ("a relative path", "models/chat.gguf"),
    ("an equals sign and brackets", "/home/learner/[x]=y/chat.gguf"),
    ("a colon and a star", "/home/learner/a:b*c/chat.gguf"),
    # Line breaks `str.splitlines()` knows, which the preset does not refuse.
    ("a vertical tab", "/home/learner/a\x0bb/chat.gguf"),
    ("a form feed", "/home/learner/a\x0cb/chat.gguf"),
    ("a file separator", "/home/learner/a\x1cb/chat.gguf"),
    ("a next line", "/home/learner/a\x85b/chat.gguf"),
    ("a line separator", "/home/learner/a\u2028b/chat.gguf"),
    ("an escape", "/home/learner/a\x1bb/chat.gguf"),
    ("a zero-width space", "/home/learner/a\u200bb/chat.gguf"),
]

REFUSED_PATHS: list[tuple[str, str]] = [
    ("semicolon", _linux("data;folder", "models", "the-model.gguf")),
    ("hash", _linux("data#folder", "models", "the-model.gguf")),
    ("CR", _linux("data\rfolder", "models", "the-model.gguf")),
    ("LF", _linux("data\nfolder", "models", "the-model.gguf")),
    ("CRLF", _linux("data\r\nfolder", "models", "the-model.gguf")),
    ("Windows, semicolon", _windows("data;folder", "the-model.gguf")),
    ("apostrophe and hash", "/home/seán o'brien/#1/the-model.gguf"),
    ("both quotes and a semicolon", '/home/it\'s "here";/the-model.gguf'),
    ("an escape and a hash", "/home/a\x1bb#/the-model.gguf"),
    ("a zero-width space and a semicolon", "/home/a\u200bb;/the-model.gguf"),
    ("a next line and a LF", "/home/a\x85b\n/the-model.gguf"),
    ("an emoji and a hash", "/home/🎧#/the-model.gguf"),
    ("a semicolon in the file name", "/home/learner/the-model;1.gguf"),
    ("a lone semicolon", ";"),
]

REFUSED_ALIASES: list[tuple[str, str]] = [
    ("empty", ""),
    ("closing bracket", "chat]medium"),
    ("LF", "chat\nmedium"),
    ("CR", "chat\rmedium"),
    ("semicolon", "chat;medium"),
    ("hash", "chat#medium"),
    ("opening bracket", "chat[medium"),
    ("the global section", "*"),
    ("star", "chat*"),
    ("colon (its tag is rewritten)", "gemma-3-4b-it:Q4_K_M"),
    ("blank", "   "),
    ("leading space", " chat-medium"),
    ("leading tab", "\tchat-medium"),
    ("a tab alone", "\t"),
    ("a no-break space alone", "\u00a0"),
    ("an ideographic space alone", "\u3000"),
    ("a next line alone", "\x85"),
    ("a file separator alone", "\x1c"),
    ("a unit separator alone", "\x1f"),
    ("blanks Python strips", "\x1c\x1d\x1e\x1f \u2003"),
    ("an apostrophe and a bracket", "chat'o]"),
    ("both quotes and a colon", 'it\'s "here":x'),
    ("an escape and a star", "\x1b*"),
    ("a zero-width space and a colon", "\u200b:"),
    ("a backslash and a hash", "a\\b#"),
    ("accents and a bracket", "voz española]"),
]

KEPT_ALIASES: list[str] = [
    "chat-medium",
    "gemma-3-4b-it",
    "ggml-org/gemma-3-4b-it-GGUF",
    "Qwen2.5_7B.instruct",
    "voz española",
    "default",
    "chat medium ",
    "chat\t",
    "\u00a0chat",
    "\u3000chat",
    "\x0bchat",
    "\x1fchat",
    "\u200b",
    "\u180e",
    "\ufeff",
    "Kokoro",
    "=",
    "chat=medium",
    '"quoted"',
    "it's",
    "🎧",
    "a\\b",
    "x" * 200,
]


def _preset_cases() -> list[tuple[str, list[dict[str, Any]]]]:
    cases: list[tuple[str, list[dict[str, Any]]]] = [
        ("Kokoro and a chat model", [KOKORO, CHAT]),
        ("no models", []),
        ("Kokoro alone", [KOKORO]),
        ("a chat model alone", [CHAT]),
        ("every field", [_model("chat-large", _linux("m", "l.gguf"), _linux("m", "p.gguf"), 4096)]),
        ("a context of zero", [_model("chat-small", _linux("m", "s.gguf"), ctx=0)]),
        ("the largest context", [_model("chat-small", _linux("m", "s.gguf"), ctx=U32_MAX)]),
        (
            "the three tiers",
            [_model(entry.alias, _linux("models", entry.alias + ".gguf")) for entry in LOCAL_CHAT],
        ),
        ("two aliases differing in case", [KOKORO, {**CHAT, "alias": "Kokoro"}]),
        ("one file under two aliases", [KOKORO, {**KOKORO, "alias": "voice"}]),
    ]
    cases += [(f"kept path: {name}", [_model("chat-small", path)]) for name, path in KEPT_PATHS]
    cases += [
        (f"kept mmproj: {name}", [_model("kokoro", KOKORO["model"], path)])
        for name, path in KEPT_PATHS
    ]
    cases += [
        (f"refused model: {name}", [CHAT, _model("kokoro", path, KOKORO["mmproj"])])
        for name, path in REFUSED_PATHS
    ]
    cases += [
        (f"refused mmproj: {name}", [CHAT, _model("kokoro", KOKORO["model"], path)])
        for name, path in REFUSED_PATHS
    ]
    cases += [
        (f"refused alias: {name}", [KOKORO, _model(alias, CHAT["model"])])
        for name, alias in REFUSED_ALIASES
    ]
    cases += [
        (f"kept alias: {alias!r}", [KOKORO, _model(alias, CHAT["model"])]) for alias in KEPT_ALIASES
    ]
    cases += [
        ("an alias twice", [KOKORO, CHAT, {**KOKORO, "alias": CHAT["alias"]}]),
        ("an alias twice, in a row", [CHAT, CHAT]),
        (
            "a kept alias with a refused path names the alias",
            [_model("voz española 'x'", "/home/a;b/the-model.gguf")],
        ),
        # The order of the checks: each model's alias, then its model, then its mmproj.
        (
            "a refused mmproj before a refused alias",
            [
                _model("kokoro", KOKORO["model"], "/home/a#/first.gguf"),
                _model("chat]", CHAT["model"]),
            ],
        ),
        (
            "a refused model and mmproj: the model",
            [_model("kokoro", "/home/a;/model.gguf", "/home/b#/mmproj.gguf")],
        ),
        ("a refused alias and model: the alias", [_model("chat*", "/home/a;/model.gguf")]),
        (
            "a repeated alias with a refused path: the alias",
            [
                CHAT,
                _model(CHAT["alias"], "/home/a;/model.gguf"),
            ],
        ),
        (
            "a refused path after a repeated alias",
            [
                KOKORO,
                _model("chat", "/home/a#/model.gguf"),
                _model("kokoro", CHAT["model"]),
            ],
        ),
    ]
    return cases


def _router_model(fields: dict[str, Any]) -> RouterModel:
    for name in ("model", "mmproj"):
        path = fields[name]
        if path is not None:
            assert str(PurePosixPath(path)) == path, f"not a normalized path: {path!r}"
    return RouterModel(
        alias=fields["alias"],
        model=Path(fields["model"]),
        mmproj=None if fields["mmproj"] is None else Path(fields["mmproj"]),
        ctx_size=fields["ctx_size"],
    )


def _preset(name: str, models: list[dict[str, Any]]) -> dict[str, Any]:
    case: dict[str, Any] = {"name": name, "models": models}
    try:
        case["ok"] = router_preset([_router_model(model) for model in models])
    except PresetPathError as error:
        case["error"] = str(error)
    return case


# ---------------------------------------------------------------- command lines

BINARIES = [
    _windows("engines", "llama", "llama-server.exe"),
    "/opt/voice tutor/engines/llama/llama-server",
    "/home/seán o'brien/engines;#/llama-server",
    "/home/learner/a\nb/llama-server",
    "/home/田中 太郎/🎧/llama-server",
    "llama-server",
    "-weird/llama-server",
]
PRESETS = [
    _windows("run", "models.ini"),
    _linux("run", "models.ini"),
    '/home/it\'s "here";#/run/models.ini',
    "run/models.ini",
]
PORTS = [0, 1, 8080, 41234, 65535]
MODELS_MAX = [0, 1, 2, 3, U32_MAX]
WHISPER_MODELS = [
    _windows("models", "ggml-small.en-q8_0.bin"),
    _linux("models", "ggml-small.en-q8_0.bin"),
    "models--ggerganov--whisper.cpp/snapshots/5359861c/ggml-small.en-q8_0.bin",
    "/home/a;b#c\r\nd/ggml-base.en.bin",
    "-m",
]


def _checked(path: str) -> Path:
    assert str(PurePosixPath(path)) == path, f"not a normalized path: {path!r}"
    return Path(path)


def _llama_argv() -> list[dict[str, Any]]:
    cases = []
    for binary in BINARIES:
        for preset in PRESETS:
            cases.append((binary, 41234, preset, 2))
    for port in PORTS:
        cases.append((BINARIES[1], port, PRESETS[1], 2))
    for models_max in MODELS_MAX:
        cases.append((BINARIES[0], 41234, PRESETS[0], models_max))
    return [
        {
            "binary": binary,
            "port": port,
            "preset": preset,
            "models_max": models_max,
            "argv": llama_argv(
                _checked(binary), port=port, preset=_checked(preset), models_max=models_max
            ),
        }
        for binary, port, preset, models_max in cases
    ]


def _whisper_argv() -> list[dict[str, Any]]:
    binaries = [
        _windows("engines", "whisper", "whisper-server.exe"),
        "/opt/voice tutor/engines/whisper/whisper-server",
        "/home/田中 太郎/🎧;/whisper-server",
    ]
    cases = [(binary, 41235, model) for binary in binaries for model in WHISPER_MODELS]
    cases += [(binaries[1], port, WHISPER_MODELS[1]) for port in PORTS]
    return [
        {
            "binary": binary,
            "port": port,
            "model": model,
            "argv": whisper_argv(_checked(binary), port=port, model=_checked(model)),
        }
        for binary, port, model in cases
    ]


# ---------------------------------------------------------------- the GPUs

INTEGRATED_CASES: list[tuple[str, int, int]] = [
    ("the maintainer's Lunar Lake", 23699, 31599),
    ("Lunar Lake, 32 GiB", 23699, 32768),
    ("a discrete 8 GiB card", 8192, 32768),
    ("most of the RAM", 12288, 16384),
    ("exactly half", 16384, 32768),
    ("just under half", 16383, 32768),
    ("a 16 GB card in 32 GB", 16384, 32768),
    ("a 16 GB card as it reports itself, in 32 GB", 16368, 32768),
    ("no RAM known", 8192, 0),
    ("no memory and no RAM", 0, 0),
    ("no memory", 0, 1),
    ("more than the RAM", 65536, 32768),
    ("the largest i64 against itself", I64_MAX, I64_MAX),
    ("a double one past i64", 2**62, I64_MAX),
    ("a double past i64, against no RAM", I64_MAX, 0),
    ("half of the largest i64, rounded up", I64_MAX // 2 + 1, I64_MAX),
    ("half of the largest i64, rounded down", I64_MAX // 2, I64_MAX),
    ("half of the largest i64, against one less", I64_MAX // 2, I64_MAX - 1),
]

# ---------------------------------------------------------------- the recommendation


def _discrete(free_mb: int, total_mb: int = 16384) -> dict[str, Any]:
    return {"name": "Discrete GPU", "total_mb": total_mb, "free_mb": free_mb, "integrated": False}


def _integrated(free_mb: int, total_mb: int = 23699) -> dict[str, Any]:
    return {
        "name": "Intel(R) Graphics (LNL)",
        "total_mb": total_mb,
        "free_mb": free_mb,
        "integrated": True,
    }


SMALL, MEDIUM, LARGE = LOCAL_CHAT
ALL = [entry.key for entry in LOCAL_CHAT]


def _fits(tier: LocalChatEntry) -> int:
    return tier.approx_mb + MARGIN_MB


def _recommend_cases() -> list[tuple[str, list[dict[str, Any]], list[str]]]:
    cases: list[tuple[str, list[dict[str, Any]], list[str]]] = [
        # test_recommend.py's table.
        ("discrete 8192 free", [_discrete(8192)], ALL),
        ("discrete 12000 free", [_discrete(12000)], ALL),
        ("integrated 13000 free: capped", [_integrated(13000)], ALL),
        ("discrete 2000 free", [_discrete(2000)], ALL),
        ("no GPU", [], ALL),
        ("the best of two discrete GPUs", [_discrete(3000), _discrete(8192)], ALL),
        ("discrete 3000 and 9000", [_discrete(3000), _discrete(9000)], ALL),
        ("order does not matter", [_discrete(8192), _discrete(3000)], ALL),
        ("integrated with room for small only", [_integrated(3000)], ALL),
        ("integrated with room for nothing", [_integrated(2000)], ALL),
        ("integrated with lots of memory", [_integrated(64000, total_mb=65536)], ALL),
        ("discrete wins", [_integrated(13000), _discrete(12000)], ALL),
        ("integrated wins", [_integrated(13000), _discrete(2000)], ALL),
        ("two GPUs, neither fits", [_discrete(1000), _discrete(2000)], ALL),
        ("a big card that is full", [_discrete(2000, total_mb=24576)], ALL),
        ("no large on offer", [_discrete(12000)], [SMALL.key, MEDIUM.key]),
        ("only large, which does not fit", [_discrete(8192)], [LARGE.key]),
        ("only large, capped away", [_integrated(64000, total_mb=65536)], [LARGE.key]),
        ("the tiers reversed", [_discrete(12000)], list(reversed(ALL))),
        ("no tiers", [_discrete(12000)], []),
        ("no tiers and no GPU", [], []),
        ("only small, on an integrated GPU", [_integrated(64000)], [SMALL.key]),
        ("a tier listed twice", [_discrete(5000)], [MEDIUM.key, MEDIUM.key]),
        # The Lunar Lake laptop: integrated, with room for large.
        ("Lunar Lake, b12556's free memory", [_integrated(11301)], ALL),
        ("Lunar Lake, test_system_probe's free memory", [_integrated(15088)], ALL),
        ("a 16 GB discrete card", [_discrete(15800, total_mb=16384)], ALL),
        ("a 16 GB card taken for integrated", [_integrated(15800, total_mb=16384)], ALL),
        ("no free memory", [_discrete(0)], ALL),
        ("the largest i64 free", [_discrete(I64_MAX, total_mb=I64_MAX)], ALL),
        ("the largest i64 free, integrated", [_integrated(I64_MAX, total_mb=I64_MAX)], ALL),
        ("many GPUs, the best last", [_discrete(100)] * 5 + [_discrete(9000)], ALL),
    ]
    # Each tier's edge, discrete and integrated.
    for tier in LOCAL_CHAT:
        for delta in (-1, 0, 1):
            free = _fits(tier) + delta
            cases.append((f"discrete, {tier.tier} {delta:+d}", [_discrete(free)], ALL))
            cases.append((f"integrated, {tier.tier} {delta:+d}", [_integrated(free)], ALL))
    return cases


def _recommend(name: str, gpus: list[dict[str, Any]], tiers: list[str]) -> dict[str, Any]:
    entries = []
    for slug in tiers:
        entry = local_chat_entry(slug)
        assert entry is not None, slug
        entries.append(entry)
    advice = recommend([GpuInfo(**gpu) for gpu in gpus], tuple(entries))
    return {
        "name": name,
        "gpus": gpus,
        "tiers": tiers,
        "recommendation": advice.model_dump(mode="json"),
    }


def _gpus_as_the_probe_reads(text: str, ram_total_mb: int) -> list[GpuInfo]:
    """`LocalSystemProbe.gpus` after the listing: the `uma` flag, else the heuristic."""
    uma = parse_uma(text)
    return [
        GpuInfo(
            name=device.name,
            total_mb=device.total_mb,
            free_mb=device.free_mb,
            integrated=uma.get(device.device_id, is_integrated(device, ram_total_mb)),
        )
        for device in parse_devices(text)
    ]


RX_7800_XT = "  Vulkan0: AMD Radeon RX 7800 XT (16384 MiB, 15800 MiB free)\n"
RX_7800_XT_UMA = _uma_line(0, "AMD Radeon RX 7800 XT", "0") + "\n"

PROBE_CASES: list[tuple[str, str, int]] = [
    ("no GPU", "Available devices:\n", 32768),
    ("no output", "", 32768),
    ("an integrated GPU of 23,699 MiB in 32 GB (b12556)", B12556, 32768),
    ("the same, Python's merged stream", B12556_MERGED, 32768),
    ("the same, as MemTotal reads 32 GB", B12556, 31599),
    ("the same without its uma line: the heuristic", B12556_STDOUT, 32768),
    ("a 16 GB discrete card, uma: 0", "Available devices:\n" + RX_7800_XT + RX_7800_XT_UMA, 32768),
    ("a 16 GB discrete card without a uma line", "Available devices:\n" + RX_7800_XT, 32768),
    ("a 16 GB discrete card in 64 GB", "Available devices:\n" + RX_7800_XT, 65536),
    ("the Lunar Lake laptop, the verbose test output", VERBOSE_OUTPUT, 31599),
    (
        "a discrete card and an integrated one",
        TWO_GPUS + _uma_line(0, "NVIDIA", "0") + "\n" + _uma_line(1, "AMD 780M", "1"),
        32768,
    ),
    ("a CUDA card: the heuristic", CUDA, 32768),
    ("no RAM known: every GPU integrated", B12556_STDOUT, 0),
    (
        "a uma flag for another device",
        "Available devices:\n" + RX_7800_XT + _uma_line(1, "Other", "1"),
        32768,
    ),
]


def _probe(name: str, text: str, ram_total_mb: int) -> dict[str, Any]:
    gpus = _gpus_as_the_probe_reads(text, ram_total_mb)
    return {
        "name": name,
        "text": text,
        "ram_total_mb": ram_total_mb,
        "gpus": [gpu.model_dump(mode="json") for gpu in gpus],
        "recommendation": recommend(gpus).model_dump(mode="json"),
    }


# ---------------------------------------------------------------- failure windows

WINDOW_SCRIPTS: list[tuple[str, list[tuple[Any, ...]]]] = [
    (
        "gives up after five in ten minutes",
        [
            ("record", 0),
            ("given_up", 0),
            ("record", 60),
            ("given_up", 60),
            ("record", 120),
            ("given_up", 120),
            ("record", 180),
            ("given_up", 180),
            ("record", 240),
            ("given_up", 240),
            ("given_up", 300),
        ],
    ),
    (
        "needs the five within ten minutes",
        [
            ("record", 0),
            ("record", 150),
            ("record", 300),
            ("record", 450),
            ("record", 601),
            ("given_up", 601),
            ("record", 610),
            ("given_up", 610),
        ],
    ),
    (
        "forgets failures older than ten minutes",
        [
            ("record", 0),
            ("record", 60),
            ("record", 120),
            ("record", 180),
            ("record", 240),
            ("given_up", 700),
            ("given_up", 10_000),
        ],
    ),
    (
        "reset starts over",
        [
            ("record", 0),
            ("record", 60),
            ("record", 120),
            ("record", 180),
            ("record", 240),
            ("reset",),
            ("given_up", 240),
            ("record", 250),
            ("record", 260),
            ("record", 270),
            ("record", 280),
            ("given_up", 280),
            ("record", 290),
            ("given_up", 290),
        ],
    ),
    (
        "exactly ten minutes old still counts",
        [
            ("record", 0),
            ("record", 1),
            ("record", 2),
            ("record", 3),
            ("record", 4),
            ("given_up", 600),
            ("given_up", 600.5),
            ("given_up", 604),
            ("given_up", 604.000001),
        ],
    ),
    (
        "given_up forgets for good",
        [
            ("record", 0),
            ("record", 1),
            ("record", 2),
            ("record", 3),
            ("given_up", 10_000),
            ("record", 10_001),
            ("given_up", 10_001),
        ],
    ),
    (
        "five at the same instant",
        [
            ("record", 5),
            ("record", 5),
            ("record", 5),
            ("record", 5),
            ("given_up", 5),
            ("record", 5),
            ("given_up", 5),
            ("given_up", 605),
            ("given_up", 605.25),
        ],
    ),
    (
        "more than five",
        [("record", t) for t in range(0, 70, 10)]
        + [("given_up", 60), ("given_up", 605), ("given_up", 615), ("given_up", 625)],
    ),
    ("empty", [("given_up", 0), ("reset",), ("given_up", 1e12)]),
    (
        "fractional seconds",
        [
            ("record", 0.25),
            ("record", 0.5),
            ("record", 0.75),
            ("record", 1.0),
            ("record", 1.25),
            ("given_up", 600.25),
            ("given_up", 600.2500001),
        ],
    ),
]


def _window(name: str, script: list[tuple[Any, ...]]) -> dict[str, Any]:
    window = FailureWindow()
    steps: list[dict[str, Any]] = []
    for step in script:
        match step:
            case ("record", now):
                window.record(float(now))
                steps.append({"op": "record", "now": float(now)})
            case ("given_up", now):
                steps.append(
                    {"op": "given_up", "now": float(now), "expected": window.given_up(float(now))}
                )
            case ("reset",):
                window.reset()
                steps.append({"op": "reset"})
            case _:
                raise AssertionError(step)
    return {"name": name, "steps": steps}


# ---------------------------------------------------------------- the golden


def _device(device: GpuDevice) -> dict[str, Any]:
    return {
        "name": device.name,
        "total_mb": device.total_mb,
        "free_mb": device.free_mb,
        "device_id": device.device_id,
    }


def _no_digits_past_ascii(text: str) -> None:
    assert all(c.isascii() for c in text if c.isdigit()), f"a digit beyond ASCII: {text!r}"


def _numbers_fit(devices: list[GpuDevice]) -> None:
    for device in devices:
        assert 0 <= device.total_mb <= I64_MAX, device
        assert 0 <= device.free_mb <= I64_MAX, device


def record() -> None:
    for _, text in DEVICE_TEXTS + UMA_TEXTS:
        _no_digits_past_ascii(text)
        _numbers_fit(parse_devices(text))
    names = [name for name, _ in DEVICE_TEXTS]
    assert len(set(names)) == len(names), "duplicate device case names"
    names = [name for name, _ in UMA_TEXTS]
    assert len(set(names)) == len(names), "duplicate uma case names"
    presets = _preset_cases()
    names = [name for name, _ in presets]
    assert len(set(names)) == len(names), "duplicate preset case names"
    golden = {
        "constants": {
            "BACKOFF_S": list(BACKOFF_S),
            "GIVE_UP_FAILURES": GIVE_UP_FAILURES,
            "GIVE_UP_WINDOW_S": GIVE_UP_WINDOW_S,
            "START_TIMEOUT_S": START_TIMEOUT_S,
            "MARGIN_MB": MARGIN_MB,
            "LOCAL_CHAT": [
                {
                    "slug": entry.key,
                    "tier": entry.tier,
                    "model_id": entry.model_id,
                    "alias": entry.alias,
                    "label": entry.label,
                    "approx_mb": entry.approx_mb,
                }
                for entry in LOCAL_CHAT
            ],
            "chat_single_file_repos": sorted(chat_single_file_repos()),
        },
        "backoff_s": [[n, backoff_s(n)] for n in [*range(11), 1000, U32_MAX]],
        "failure_window": [_window(name, script) for name, script in WINDOW_SCRIPTS],
        "router_preset": [_preset(name, models) for name, models in presets],
        "llama_argv": _llama_argv(),
        "whisper_argv": _whisper_argv(),
        "parse_devices": [
            {"name": name, "text": text, "devices": [_device(d) for d in parse_devices(text)]}
            for name, text in DEVICE_TEXTS
        ],
        "parse_uma": [
            {"name": name, "text": text, "uma": parse_uma(text)} for name, text in UMA_TEXTS
        ],
        "is_integrated": [
            {
                "name": name,
                "total_mb": total,
                "ram_total_mb": ram,
                "integrated": is_integrated(GpuDevice("GPU", total, 1024), ram),
            }
            for name, total, ram in INTEGRATED_CASES
        ],
        "recommend": [_recommend(*case) for case in _recommend_cases()],
        "probe": [_probe(*case) for case in PROBE_CASES],
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    refused = sum("error" in case for case in golden["router_preset"])
    print(
        f"{len(golden['router_preset'])} presets ({refused} refused), "
        f"{len(golden['llama_argv'])} + {len(golden['whisper_argv'])} command lines, "
        f"{len(golden['parse_devices'])} device texts, {len(golden['parse_uma'])} uma texts, "
        f"{len(golden['recommend'])} recommendations, {len(golden['probe'])} listings; "
        f"{OUTPUT.stat().st_size} bytes"
    )


if __name__ == "__main__":
    record()
