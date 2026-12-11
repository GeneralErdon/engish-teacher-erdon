"""Record `speech_domain.json`: the speech models' catalog and rules in the Python api
(`vt_api.domain.speech`) and its audio helpers (`vt_api.domain.audio`), for
`services/api/tests/speech_domain.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_speech_domain.py

An entry is every field of the dataclass, in its order, except that its `key` is written as
`slug`: gitleaks takes `"key": "<text>"` for a credential.

The sections:
- `constants`: the public constants, `LOCAL_VOICE` and `LOCAL_BASE_Q8` as entries.
- `catalogs`: `catalog(kind, default_model_id, engine, local=local)` for every kind, engine and
  mode, with the configured defaults of both modes, a default from each list, and unknown ones:
  a repository, a single file, no slash, empty, and names whose slug lowercases letters beyond
  ASCII (a final sigma, a dotted capital I) or replaces `.` and `_`.
- `entry`: keys (`slug`), and the entry `entry(key)` finds (`null` for none).
- `entry_for`: model ids, and the entry `entry_for(model_id)` finds (`null` for none).
- `configured_keys`: unknown defaults and the key and label of the entry `catalog` adds for them
  (recognition, Speaches): `str.lower()` beyond ASCII, the final sigma in its contexts (a `.` or
  `'` between letters is case-ignorable, a `_` is not, and the slug lowercases before it replaces
  them), letters whose lowercase is longer, and scripts with case.
- `unicode_17_keys`: the same for letters whose case is new in Unicode 17 (Python's tables are
  Unicode 16), with Python's key and the key Rust gives with Unicode 17's tables: a deliberate,
  ledgered difference, as for the provider names of `domain_llm.json`.
- `single_file_repos`: GPU defaults of the form `VT_STT_GPU_MODEL` allows (`org/name/file`), and
  a whole repository, with the repositories, sorted. `single_file_repos_refused`: defaults that
  name no model, and the `ValueError` Python raises (the config's pattern keeps them out).
- `split_model_id`: model ids, and the repository and file, or `ValueError`'s message. The message
  holds the id's `repr`, so the refused ids include quotes, a backslash, control characters, an
  invisible one and letters beyond ASCII.
- `transcription_timeout_s` and `duration_s`: inputs and results. Every float is its `repr`, so
  it parses back to the same bits. Some inputs are turns whose `30 + 3 * audio_s`, rounded after
  each operation, is not what one fused multiply-add gives.
- `to_wav`: PCM bytes (a fixed pattern) and a sample rate, with the WAV bytes, both in hex.

Unknown model ids are structured, not random; nothing here looks like a credential.
"""

import dataclasses
import json
import math
from pathlib import Path
from typing import Any

from vt_api.domain import speech
from vt_api.domain.audio import duration_s, to_wav
from vt_api.domain.speech import (
    CATALOG,
    DEFAULT_GPU_MODEL,
    KOKORO_ALIAS,
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_BASE_Q8,
    LOCAL_VOICE,
    LOCAL_VOICE_SPEED_FACTOR,
    PIPER_SAMPLE_RATE_HZ,
    CatalogEntry,
    catalog,
    entry,
    entry_for,
    single_file_repos,
    split_model_id,
    transcription_timeout_s,
)

OUTPUT = Path(__file__).with_name("speech_domain.json")

DEFAULT_STT = "Systran/faster-distil-whisper-small.en"
DEFAULT_TTS = "speaches-ai/Kokoro-82M-v1.0-ONNX"
LOCAL_KOKORO = "ggml-org/Kokoro-82M-GGUF"

GREEK_CAPITAL_SIGMA = chr(0x03A3)
GREEK_CAPITAL_ALPHA = chr(0x0391)
CAPITAL_I_WITH_DOT = chr(0x0130)
U_WITH_DIAERESIS = chr(0x00FC)
E_WITH_ACUTE = chr(0x00E9)
ZERO_WIDTH_SPACE = chr(0x200B)
KEY_EMOJI = chr(0x1F511)
GREEK_CAPITAL_BETA = chr(0x0392)
COMBINING_ACUTE = chr(0x0301)

DEFAULTS: list[str] = [
    DEFAULT_STT,
    DEFAULT_TTS,
    DEFAULT_GPU_MODEL,
    LOCAL_KOKORO,
    LOCAL_BASE_Q8.model_id,
    "Systran/faster-whisper-tiny.en",
    "speaches-ai/piper-en_GB-alan-medium",
    "ggerganov/whisper.cpp/ggml-large-v3-turbo.bin",
    "acme/whisper-x",
    "acme/ggml/ggml-tiny.bin",
    "Org/Model_Name.V2",
    "whisper-1",
    "",
    "acme/",
    f"acme/V{U_WITH_DIAERESIS.upper()}_{GREEK_CAPITAL_SIGMA}{GREEK_CAPITAL_ALPHA}{GREEK_CAPITAL_SIGMA}",
    f"acme/{CAPITAL_I_WITH_DOT}stanbul.Q8",
]

KINDS = ["recognition", "voice"]
ENGINES = ["openai", "whispercpp"]

KEYS: list[str] = [
    *(e.key for e in CATALOG),
    LOCAL_BASE_Q8.key,
    "configured-acme-whisper-x",
    "Kokoro",
    "nope",
    "",
]

MODEL_IDS: list[str] = [
    *(e.model_id for e in CATALOG),
    LOCAL_VOICE.model_id,
    LOCAL_BASE_Q8.model_id,
    "systran/faster-whisper-tiny.en",
    "Systran/faster-whisper-tiny.en/",
    "ggml-base.en.bin",
    "nope/nope",
    "",
]

GPU_DEFAULTS: list[str] = [
    DEFAULT_GPU_MODEL,
    "acme/ggml/ggml-tiny.bin",
    "ggerganov/whisper.cpp/ggml-other.bin",
    LOCAL_BASE_Q8.model_id,
    "Org/Name.V2/file_name.bin",
    "acme/whole-repo",
]

GPU_DEFAULTS_REFUSED: list[str] = ["not-a-model", "a/b/c/d", "a//b", ""]

ALPHA, SIGMA, BETA = GREEK_CAPITAL_ALPHA, GREEK_CAPITAL_SIGMA, GREEK_CAPITAL_BETA

CONFIGURED_IDS: list[str] = [
    "acme/A.B_C.D",
    f"acme/{E_WITH_ACUTE.upper()}COLE",
    f"acme/{ALPHA}{SIGMA}",
    f"acme/{SIGMA}",
    f"acme/{SIGMA}{SIGMA}",
    f"acme/{ALPHA}{SIGMA}.{BETA}",
    f"acme/{ALPHA}{SIGMA}_{BETA}",
    f"acme/{ALPHA}{SIGMA}'{BETA}",
    f"acme/{ALPHA}{SIGMA}{COMBINING_ACUTE}",
    f"acme/{ALPHA}{SIGMA}{COMBINING_ACUTE}{BETA}",
    f"acme/{ALPHA}.{SIGMA}",
    f"acme/{ALPHA}{SIGMA}-{BETA}",
    f"acme/{ALPHA}{SIGMA}1",
    f"acme/{chr(0x1E9E)}",  # the capital sharp s
    f"acme/{chr(0x01C5)}emal",  # a titlecase digraph
    f"acme/{CAPITAL_I_WITH_DOT}",  # lowercases to two code points
    f"acme/{chr(0x2126)}{chr(0x212A)}{chr(0x212B)}",  # the ohm, kelvin and angstrom signs
    f"acme/{chr(0x13A0)}",  # Cherokee
    f"acme/{chr(0x10400)}",  # Deseret
    f"acme/{chr(0x1C90)}",  # Georgian Mtavruli
    f"acme/{chr(0x1F88)}",  # Greek with a prosgegrammeni
]

# (default, the key Rust gives with Unicode 17's tables)
UNICODE_17_IDS: list[tuple[str, str]] = [
    (f"acme/{chr(0xA7CE)}", f"configured-{chr(0xA7CF)}"),  # a pharyngeal voiced fricative
    (f"acme/{chr(0x16EA0)}", f"configured-{chr(0x16EBB)}"),  # Beria Erfe
    # A cased letter in Unicode 16, no longer in Unicode 17: the sigma before it becomes
    # word-final.
    (
        f"acme/{ALPHA}{SIGMA}{chr(0x0295)}",
        f"configured-{chr(0x03B1)}{chr(0x03C2)}{chr(0x0295)}",
    ),
]
RUST_UNICODE = "17.0.0"

SPLIT_IDS: list[str] = [
    "org/name",
    "org/name/file.bin",
    LOCAL_VOICE.model_id,
    LOCAL_BASE_Q8.model_id,
    " / ",
    "a/b/c",
    f"{E_WITH_ACUTE}/{KEY_EMOJI}/x.bin",
    "a/b/c/d",
    "a//b",
    "a",
    "",
    "a/b/",
    "/a/b",
    "a/b/c/",
    "/",
    "//",
    "a/b/c/d/e",
    "it's/a/b/c",
    'say "hi"',
    "both ' and \"",
    "back\\slash",
    "new\nline",
    "tab\there",
    "nul\x00byte",
    "bell\x07",
    "delete\x7f",
    f"zero{ZERO_WIDTH_SPACE}width",
    f"caf{E_WITH_ACUTE}",
    f"key {KEY_EMOJI}",
    f"nbsp{chr(0xA0)}x",
    f"nel{chr(0x85)}",
    f"soft{chr(0xAD)}hyphen",
    f"bom{chr(0xFEFF)}",
    f"line{chr(0x2028)}separator",
    f"private{chr(0xE000)}use",
    f"last{chr(0x10FFFF)}",
    f"unassigned{chr(0x0378)}",
    f"new in Unicode 17 {chr(0xA7CE)}",  # unassigned in Python's Unicode 16
    f"combining e{COMBINING_ACUTE}",
    f"fullwidth {chr(0xFF21)}",
    f"tag{chr(0xE0041)}",
    "escape\x1b",
]

# Turns (bytes at 16 kHz) whose `30 + 3 * audio_s`, rounded after each operation, is not one
# fused multiply-add's.
DOUBLE_ROUNDED_TURNS: list[int] = [8_028, 8_097, 32_008, 160_001]

AUDIO_SECONDS: list[float] = [
    0,
    0.3,
    1,
    2.5,
    10,
    300,
    0.1,
    1e-9,
    123.456,
    3599.9,
    *(size / 32_000 for size in DOUBLE_ROUNDED_TURNS),
]

# (size_bytes, sample_rate)
DURATIONS: list[tuple[int, int]] = [
    (0, 16_000),
    (1, 16_000),
    (2, 16_000),
    (3, 16_000),
    (31_999, 16_000),
    (32_000, 16_000),
    (48_000, 24_000),
    (44_100, 22_050),
    (1, 24_000),
    (9_600_000, 16_000),
]

# (name, byte count, sample rate)
WAVS: list[tuple[str, int, int]] = [
    ("no samples", 0, 16_000),
    ("one sample", 2, 16_000),
    ("one second at 16 kHz (16,000 samples)", 32_000, 16_000),
    ("one byte", 1, 16_000),
    ("an odd byte count", 3, 16_000),
    ("a longer odd byte count", 1_001, 16_000),
    ("one sample at 24 kHz", 2, 24_000),
    ("one sample at 22.05 kHz", 2, 22_050),
    ("one sample at 48 kHz", 2, 48_000),
]


def _entry(item: CatalogEntry | None) -> dict[str, Any] | None:
    if item is None:
        return None
    return {
        ("slug" if name == "key" else name): value
        for name, value in dataclasses.asdict(item).items()
    }


def _pcm(size: int) -> bytes:
    """A fixed pattern, so the samples are copied, not just counted."""
    return bytes((at * 37 + 11) % 256 for at in range(size))


def _constants() -> dict[str, Any]:
    return {
        "PIPER_SAMPLE_RATE_HZ": PIPER_SAMPLE_RATE_HZ,
        "DEFAULT_GPU_MODEL": DEFAULT_GPU_MODEL,
        "KOKORO_MODEL_FILE": KOKORO_MODEL_FILE,
        "KOKORO_MMPROJ_FILE": KOKORO_MMPROJ_FILE,
        "KOKORO_ALIAS": KOKORO_ALIAS,
        "LOCAL_VOICE_SPEED_FACTOR": repr(LOCAL_VOICE_SPEED_FACTOR),
        "LOCAL_VOICE": _entry(LOCAL_VOICE),
        "LOCAL_BASE_Q8": _entry(LOCAL_BASE_Q8),
    }


def _catalogs() -> list[dict[str, Any]]:
    return [
        {
            "kind": kind,
            "engine": engine,
            "local": local,
            "default_model_id": default,
            "entries": [
                _entry(item)
                for item in catalog(kind, default, engine, local=local)  # type: ignore[arg-type]
            ],
        }
        for local in (False, True)
        for kind in KINDS
        for engine in ENGINES
        for default in DEFAULTS
    ]


def _split(model_id: str) -> dict[str, Any]:
    try:
        repo, file = split_model_id(model_id)
    except ValueError as error:
        return {"model_id": model_id, "error": str(error)}
    return {"model_id": model_id, "repo": repo, "file": file}


def _configured(default: str) -> tuple[str, str]:
    """The key and label of the entry `catalog` adds for `default`."""
    added = catalog("recognition", default)[-1]
    assert added.model_id == default, default
    assert added.key.startswith("configured-"), added.key
    return added.key, added.label


def _unicode_17_keys() -> list[dict[str, Any]]:
    cases = []
    for default, rust_key in UNICODE_17_IDS:
        python_key, label = _configured(default)
        assert python_key != rust_key, f"Python lowercases {default!r} now: drop the difference"
        cases.append(
            {
                "default_model_id": default,
                "python_key": python_key,
                "rust_key": rust_key,
                "label": label,
                "rust_follows_unicode": RUST_UNICODE,
            }
        )
    return cases


def _refused_gpu_default(gpu_default: str) -> dict[str, str]:
    try:
        single_file_repos(gpu_default)
    except ValueError as error:
        return {"gpu_default": gpu_default, "error": str(error)}
    raise AssertionError(f"{gpu_default!r} names a model")


def _wav(name: str, size: int, rate: int) -> dict[str, Any]:
    pcm = _pcm(size)
    wav = to_wav(pcm, rate)
    assert wav[44:] == pcm, name
    return {"name": name, "sample_rate_hz": rate, "pcm_hex": pcm.hex(), "wav_hex": wav.hex()}


def _unique(items: list[Any], section: str) -> None:
    duplicates = [item for item in items if items.count(item) > 1]
    assert not duplicates, f"{section}: duplicates {duplicates}"


def record() -> None:
    sections: list[tuple[list[Any], str]] = [
        (DEFAULTS, "defaults"),
        (KEYS, "keys"),
        (MODEL_IDS, "model ids"),
        (GPU_DEFAULTS, "GPU defaults"),
        (GPU_DEFAULTS_REFUSED, "refused GPU defaults"),
        (CONFIGURED_IDS, "configured ids"),
        ([default for default, _ in UNICODE_17_IDS], "Unicode 17 ids"),
        (SPLIT_IDS, "split ids"),
        (AUDIO_SECONDS, "audio seconds"),
        (DURATIONS, "durations"),
        ([name for name, *_ in WAVS], "WAVs"),
    ]
    for items, section in sections:
        _unique(items, section)
    for size in DOUBLE_ROUNDED_TURNS:
        seconds = duration_s(size)
        assert math.fma(3.0, seconds, 30.0) != transcription_timeout_s(seconds), size
    assert set(KINDS) == set(speech.SpeechKind.__value__.__args__)  # type: ignore[attr-defined]
    assert set(ENGINES) == set(speech.SttEngine.__value__.__args__)  # type: ignore[attr-defined]
    golden = {
        "constants": _constants(),
        "catalogs": _catalogs(),
        "entry": [{"slug": key, "entry": _entry(entry(key))} for key in KEYS],
        "entry_for": [
            {"model_id": model_id, "entry": _entry(entry_for(model_id))} for model_id in MODEL_IDS
        ],
        "configured_keys": [
            dict(
                zip(
                    ("default_model_id", "key", "label"),
                    (default, *_configured(default)),
                    strict=True,
                )
            )
            for default in CONFIGURED_IDS
        ],
        "unicode_17_keys": _unicode_17_keys(),
        "single_file_repos": [
            {"gpu_default": gpu_default, "repos": sorted(single_file_repos(gpu_default))}
            for gpu_default in GPU_DEFAULTS
        ],
        "single_file_repos_refused": [
            _refused_gpu_default(gpu_default) for gpu_default in GPU_DEFAULTS_REFUSED
        ],
        "split_model_id": [_split(model_id) for model_id in SPLIT_IDS],
        "transcription_timeout_s": [
            {
                "audio_s": repr(float(seconds)),
                "timeout_s": repr(transcription_timeout_s(float(seconds))),
            }
            for seconds in AUDIO_SECONDS
        ],
        "duration_s": [
            {"size_bytes": size, "sample_rate_hz": rate, "seconds": repr(duration_s(size, rate))}
            for size, rate in DURATIONS
        ],
        "to_wav": [_wav(name, size, rate) for name, size, rate in WAVS],
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        f"{len(golden['catalogs'])} catalogs, {len(KEYS)} keys, {len(MODEL_IDS)} model ids, "
        f"{len(SPLIT_IDS)} split ids, {len(WAVS)} WAVs; {OUTPUT.stat().st_size} bytes"
    )


if __name__ == "__main__":
    record()
