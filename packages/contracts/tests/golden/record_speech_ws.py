"""Record `speech_ws.json`: how the Python api reads the speech request bodies and the WebSocket
text frames, and how it writes its WebSocket events, for
`packages/contracts/tests/speech_validation.rs` and `packages/contracts/tests/ws_validation.rs`.

Run from the repository root, then commit both files:

    uv run python packages/contracts/tests/golden/record_speech_ws.py

The golden has three parts:

- `speech`: the bodies of `PUT /v1/speech/settings`, `POST /v1/speech/models/{key}/download` and
  `POST /v1/speech/preview`, validated as `record_validation.py` describes (FastAPI's
  `TypeAdapter(Model).validate_python(json.loads(raw), from_attributes=True)`: Python mode, lax).
  Each case is `{"name", "input"}` plus `"ok"`, the body as `model_dump(mode="json")`, or
  `"errors"`, the issues with `loc` relative to the body, in pydantic's order.
- `client_events`: text frames read as `vt_api/http/ws.py` reads them,
  `CLIENT_EVENT.validate_json(text)` (JSON mode, lax), in sections. Each case is `{"name"}`
  plus the frame, as `"frame"` or, when it is too long to keep whole, as `"frame_parts"`
  (`[[piece, count], ...]`: each piece repeated `count` times, joined; a part
  `[template, count, "numbered"]` is the template `count` times with `{i}` replaced by 0, 1,
  2, ...), then either `"ok"`, the
  event as `model_dump(mode="json")`, or the `bad_event` message, `str(ValidationError)`: whole
  as `"error"`, or when too long as `"error_bytes"` (its UTF-8 length), `"error_head"` and
  `"error_tail"` (its first and last characters).
- `server_events`: `{"name", "json"}`, each event as `event.model_dump_json()` writes it: the
  text frame the api sends.
- `python`: how Python prints the values in those messages. `non_printable` lists, as
  `[first, last]` ranges, the code points `str.isprintable()` refuses (which `repr()` escapes);
  `unassigned` the ones its Unicode tables do not assign (left out of the comparison, as ruled
  in milestone 1); `floats` the `repr()` of a spread of floats.
"""

import json
import struct
import sys
import unicodedata
from pathlib import Path
from typing import Any

from pydantic import BaseModel, TypeAdapter, ValidationError

from vt_contracts.speech import DownloadRequest, SpeechSettings, VoicePreview
from vt_contracts.ws import (
    CLIENT_EVENT,
    SERVER_EVENT,
    AssistantAudioDone,
    AssistantAudioStarted,
    AssistantTextDelta,
    AssistantTextDone,
    Correction,
    CorrectionItem,
    ErrorCode,
    ErrorEvent,
    SessionReady,
    TranscriptFinal,
    TurnMetrics,
)

OUTPUT = Path(__file__).with_name("speech_ws.json")

FRAME_INLINE_MAX = 1000
"""Frames longer than this (in characters) are kept as `frame_parts`."""
ERROR_INLINE_MAX = 100_000
"""Messages longer than this (in characters) are kept as their length, head and tail."""
ERROR_ENDS = 1000
"""Characters kept at each end of a message too long to keep whole."""

MB = 1024 * 1024

# ---------------------------------------------------------------- speech request bodies

type Case = tuple[str, Any]
"""A case's name and its input (any JSON value)."""

NOT_OBJECTS: list[Case] = [
    ("a JSON array instead of an object", [1, 2]),
    ("an empty JSON array", []),
    ("a JSON string instead of an object", "openai"),
    ("JSON null instead of an object", None),
    ("a JSON number instead of an object", 42),
    ("JSON true instead of an object", True),
]

SETTINGS: dict[str, Any] = {
    "stt_model": "Systran/faster-distil-whisper-small.en",
    "stt_engine": "openai",
    "stt_gpu_model": "ggerganov/whisper.cpp/ggml-small.en-q8_0.bin",
    "tts_model": "speaches-ai/Kokoro-82M-v1.0-ONNX",
    "tts_voice": "af_heart",
    "tts_speed": 0.95,
    "max_turn_s": 120,
}
"""The Python api's speech defaults."""

PREVIEW: dict[str, Any] = {"model": "speaches-ai/Kokoro-82M-v1.0-ONNX", "voice": "af_heart"}
"""A preview without its speed."""

NOT_STRINGS: list[Case] = [
    ("null", None),
    ("an integer", 5),
    ("a float", 1.5),
    ("a boolean", True),
    ("a list", ["x"]),
    ("an object", {"id": "x"}),
]


def _string_cases(field: str, required: dict[str, Any]) -> list[Case]:
    """A plain `str` field: any string, nothing else (no lax coercion to a string)."""
    accepted: list[Case] = [
        ("empty (no length limit)", ""),
        ("surrounding spaces are kept", "  x  "),
        ("non-ASCII", "voz_española_你好"),
        ("a long string", "m" * 1000),
    ]
    return [
        (f"{field}: {name}", {**required, field: value}) for name, value in accepted + NOT_STRINGS
    ]


def _engine_cases(required: dict[str, Any]) -> list[Case]:
    engines: list[Case] = [
        ("openai", "openai"),
        ("whispercpp", "whispercpp"),
        ("wrong case", "OpenAI"),
        ("whisper.cpp spelled out", "whisper.cpp"),
        ("empty", ""),
        ("padded", " openai"),
        ("null", None),
        ("an integer", 1),
        ("a boolean", True),
        ("a list", ["openai"]),
        ("an object", {"engine": "openai"}),
    ]
    return [(f"stt_engine: {name}", {**required, "stt_engine": value}) for name, value in engines]


def _speed_cases(field: str, required: dict[str, Any]) -> list[Case]:
    """`float = Field(ge=0.7, le=1.3)` in lax Python mode: integers, booleans and numeric strings
    are numbers; `le` is checked before `ge`, so NaN reports `le` only."""
    speeds: list[Case] = [
        ("the lowest", 0.7),
        ("the highest", 1.3),
        ("the default", 0.95),
        ("just above the lowest", 0.7000000000000001),
        ("just below the highest", 1.2999999999999998),
        ("just below the lowest", 0.6999999999999998),
        ("just above the highest", 1.3000000000000003),
        ("an integer inside", 1),
        ("an integer below", 0),
        ("an integer above", 2),
        ("negative", -1),
        ("negative zero", -0.0),
        ("a large float", 1e300),
        ("a tiny float", 5e-324),
        ("the largest u64", 18446744073709551615),
        ("true reads as 1.0", True),
        ("false reads as 0.0", False),
        ("the string 1.0", "1.0"),
        ("the string 1", "1"),
        ("a padded string", " 1.0 "),
        ("a string padded with tabs and newlines", "\t1\n"),
        ("a string padded with a no-break space", "\u00a01"),
        ("a string padded with an em space", "1.0 \u2003"),
        ("a string with an exponent", "7e-1"),
        ("a string with an upper-case exponent", "13E-1"),
        ("a string with a plus sign", "+1"),
        ("a string with a trailing dot", "1."),
        ("a string with a leading dot", ".9"),
        ("a string with a sign and a leading dot", "+.9"),
        ("a string of negative zero", "-.0"),
        ("a string with an underscore", "1_0"),
        ("a string with an underscore after the dot", "1._5"),
        ("a string with an underscore before the dot", "0_.9"),
        ("a string with an underscore in the exponent", "1e1_0"),
        ("a string with a double underscore", "1__0"),
        ("a string with a leading underscore", "_1"),
        ("a string with a trailing underscore", "1_"),
        ("the string nan", "nan"),
        ("the string NaN", "NaN"),
        ("the string -nan", "-nan"),
        ("the string inf", "inf"),
        ("the string -inf", "-inf"),
        ("the string +inf", "+inf"),
        ("the string Infinity", "Infinity"),
        ("the string iNf", "iNf"),
        ("the string infinit", "infinit"),
        ("the string nan(1)", "nan(1)"),
        ("a string with many digits", "1.3000000000000000444"),
        ("a decimal comma", "1,0"),
        ("hexadecimal", "0x1"),
        ("an incomplete exponent", "1e"),
        ("a NUL after the number", "1.0\u0000"),
        ("Arabic-Indic digits", "\u0661"),
        ("full-width digits", "\uff11"),
        ("letters", "fast"),
        ("an empty string", ""),
        ("a space", " "),
        ("null", None),
        ("a list", [1]),
        ("an object", {"value": 1}),
        ("n_an", "n_an"),
        ("i_nf", "i_nf"),
        ("an underscore before the exponent", "1_e1"),
        ("an underscore after the exponent", "1e_1"),
        ("a dot and an underscore", "1._0"),
        ("an underscore and a dot", "_.5"),
        ("an exponent past the largest float", "1e1000"),
        ("a negative exponent past the largest float", "-1e1000"),
        ("an exponent past the smallest float", "1e-1000"),
        ("5000 digits", "1" * 5000),
        ("5000 fraction digits", "0." + "1" * 5000),
        ("infinity", "infinity"),
        ("+infinity", "+infinity"),
        ("-Infinity", "-Infinity"),
        ("INFINITY", "INFINITY"),
        ("nAN", "nAN"),
        ("+nan", "+nan"),
        ("an exponent without digits", "1.5e"),
        ("a dot alone", "."),
        ("a plus alone", "+"),
        ("a minus alone", "-"),
        ("an exponent alone", "e5"),
        ("a fractional exponent", "1e5.5"),
        ("two dots", "1.5.5"),
        ("a hexadecimal float", "0x1p3"),
        ("a d suffix", "1d"),
        ("an f suffix", "1f"),
        ("no-break spaces around", chr(0xA0) + "1.0" + chr(0xA0)),
        ("a zero-width space after", "1.0" + chr(0x200B)),
        ("a line separator before", chr(0x2028) + "1.0"),
        ("a next-line before", chr(0x85) + "1.0"),
        ("an information separator before", chr(0x1C) + "1.0"),
        ("a unit separator after", "1.0" + chr(0x1F)),
        ("an underscore then a space", "1_0 "),
        ("a space then an underscore", " 1_0"),
        ("a space inside", "1 0"),
        ("full-width digits and point", chr(0xFF11) + "." + chr(0xFF10)),
        ("the highest with an underscore", "1.3_0"),
        ("the lowest with an underscore", "0.7_0"),
        ("just above the highest, as a string", "1.30000000000000004"),
        ("just below the lowest, as a string", "0.69999999999999996"),
        ("a plus and a leading dot at the lowest", "+.7"),
        ("an underscore in a negative exponent", "13e-1_0"),
        ("an underscore before an exponent", "1_3e-1"),
        ("a plus exponent", "1.3e+0"),
        ("two spaces", "  "),
        ("a tab", chr(9)),
        ("negative zero as a string", "-0"),
        ("the lowest then a newline", "0.7\n"),
        ("an exponent of minus zero", "1e-0"),
        ("an exponent with an underscore", "1E0_0"),
        ("inf then an underscore", "inf_"),
        ("an underscore then inf", "_inf"),
        ("in_f", "in_f"),
        ("n_a_n", "n_a_n"),
        ("an exponent then an underscore", "1.0e1_"),
        ("an Arabic-Indic decimal", chr(0x661) + "." + chr(0x665)),
    ]
    return [(f"{field}: {name}", {**required, field: value}) for name, value in speeds]


def _turn_cases(required: dict[str, Any]) -> list[Case]:
    """`int = Field(ge=30, le=300)` in lax Python mode: a float with no fraction, a boolean and
    a numeric string are integers. Integers past 64 bits are left out: `serde_json` reads them
    as floats, which pydantic answers differently (`int_parsing_size`)."""
    turns: list[Case] = [
        ("the lowest", 30),
        ("the highest", 300),
        ("the default", 120),
        ("one below", 29),
        ("one above", 301),
        ("the Python api test's 10 s", 10),
        ("zero", 0),
        ("negative", -30),
        ("a whole float", 30.0),
        ("a whole float at the top", 300.0),
        ("a float with an exponent", 1e2),
        ("a float with a fraction", 30.5),
        ("a float just under the lowest", 29.9),
        ("a float barely past a whole number", 30.000000000000004),
        ("a float barely under a whole number", 299.99999999999994),
        ("negative zero", -0.0),
        ("a whole float in 64 bits", 1e18),
        ("a whole float past 64 bits", 9.3e18),
        ("a negative whole float past 64 bits", -9.3e18),
        ("1e19", 1e19),
        ("a large float", 1e300),
        ("the largest i64", 9223372036854775807),
        ("one past the largest i64", 9223372036854775808),
        ("the largest u64", 18446744073709551615),
        ("the smallest i64", -9223372036854775808),
        ("true reads as 1", True),
        ("false reads as 0", False),
        ("the string 30", "30"),
        ("a padded string", " 30 "),
        ("a string ending in a newline", "30\n"),
        ("a string padded with a no-break space", "\u00a030"),
        ("a string with a plus sign and zeros", "+0030"),
        ("a string with a leading zero", "030"),
        ("a string with an underscore", "3_0"),
        ("a string with an underscore and a zero fraction", "3_0.0"),
        ("a string of 1_000", "1_000"),
        ("a string with a leading underscore", "_30"),
        ("a string with a trailing underscore", "30_"),
        ("a string with a double underscore", "3__0"),
        ("a string with a zero fraction", "30.0"),
        ("a string with two zeros of fraction", "30.00"),
        ("a string with a trailing dot", "30."),
        ("a string with an underscore in the fraction", "30.0_0"),
        ("a string with a fraction", "30.5"),
        ("a string with a tiny fraction", "30.000000000000001"),
        ("a string of a bare fraction", ".0"),
        ("a string of negative zero", "-0"),
        ("a string of negative zero with a fraction", "-0.0"),
        ("a padded negative string", " -30 "),
        ("a string with an exponent", "1e2"),
        ("a string with a space inside", "30 0"),
        ("a string of 30 nines", "9" * 30),
        ("hexadecimal", "0x1e"),
        ("binary", "0b11110"),
        ("Arabic-Indic digits", "\u0663\u0660"),
        ("full-width digits", "\uff10\uff13\uff10"),
        ("the string inf", "inf"),
        ("the string nan", "nan"),
        ("letters", "long"),
        ("an empty string", ""),
        ("null", None),
        ("a list", [30]),
        ("an object", {"seconds": 30}),
        ("a plus and an underscore", "+_10"),
        ("a minus and an underscore", "-_10"),
        ("a plus and digits with an underscore", "+1_0"),
        ("a minus and digits with an underscore", "-1_0"),
        ("a plus and a minus", "+-30"),
        ("a minus and a plus", "-+30"),
        ("two pluses", "++30"),
        ("a lone plus", "+"),
        ("a lone minus", "-"),
        ("a minus after the digits", "30-"),
        ("a minus between digits", "3-0"),
        ("a zero then a minus", "0-30"),
        ("zeros then a minus", "00-30"),
        ("zeros and underscores before the digits", "0_0_30"),
        ("zeros, an underscore and digits", "00_30"),
        ("a zero, a double underscore and digits", "0__30"),
        ("a zero, an underscore and digits", "0_30"),
        ("an underscore and zeros before the digits", "_0030"),
        ("a minus, a zero, an underscore and digits", "-0_30"),
        ("a plus, a zero, an underscore and digits", "+0_30"),
        ("zeros then a trailing underscore", "0030_"),
        ("zero point zero", "0.0"),
        ("a zero, an underscore and a zero fraction", "0_.0"),
        ("zeros and a zero fraction", "00.00"),
        ("zero point", "0."),
        ("a minus, zero and a point", "-0."),
        ("a point alone", "."),
        ("a zero fraction then an underscore", "1.0_0"),
        ("an underscore then a zero fraction", "1_0.0"),
        ("a point, an underscore and a zero", "10._0"),
        ("an underscore before the point", "10_.0"),
        ("hexadecimal without digits", "0x"),
        ("zero, a space, zero", "0 0"),
        ("an Arabic-Indic digit after a zero", "0" + chr(0x663)),
        ("an information separator before the digits", chr(0x1C) + "30"),
        ("a zero-width space before the digits", chr(0x200B) + "30"),
        ("a line separator before the digits", chr(0x2028) + "30"),
        ("a NUL after the digits", "30" + chr(0)),
        ("4300 ones", "1" * 4300),
        ("4301 ones", "1" * 4301),
        ("a space and 4300 ones", " " + "1" * 4300),
        ("4300 ones and a space", "1" * 4300 + " "),
        ("a space and 4301 ones", " " + "1" * 4301),
        ("4301 ones and a space", "1" * 4301 + " "),
        ("a tab and 4301 ones", chr(9) + "1" * 4301),
        ("a plus and 4300 ones", "+" + "1" * 4300),
        ("a plus and 4301 ones", "+" + "1" * 4301),
        ("a minus and 4299 ones", "-" + "1" * 4299),
        ("a minus and 4300 ones", "-" + "1" * 4300),
        ("a space, a minus and 4300 ones", " -" + "1" * 4300),
        ("a minus, 4299 ones and a space", "-" + "1" * 4299 + " "),
        ("a zero and 4300 ones", "0" + "1" * 4300),
        ("a zero and 4301 ones", "0" + "1" * 4301),
        ("a minus, a zero and 4299 ones", "-0" + "1" * 4299),
        ("4301 zeros", "0" * 4301),
        ("4300 zeros", "0" * 4300),
        ("a minus and 4300 zeros", "-" + "0" * 4300),
        ("a plus and 4300 zeros", "+" + "0" * 4300),
        ("4300 ones and a zero fraction", "1" * 4300 + ".0"),
        ("4301 ones and a zero fraction", "1" * 4301 + ".0"),
        ("a space, 4300 ones and a zero fraction", " " + "1" * 4300 + ".0"),
        ("4298 ones and two zeros of fraction", "1" * 4298 + ".00"),
        ("a minus, 4300 ones and a zero fraction", "-" + "1" * 4300 + ".0"),
        ("a minus, 4299 ones and a zero fraction", "-" + "1" * 4299 + ".0"),
        ("4299 ones, an underscore and a one", "1" * 4299 + "_1"),
        ("4300 ones, an underscore and a one", "1" * 4300 + "_1"),
        ("a one, an underscore and 4300 ones", "1_" + "1" * 4300),
        ("2151 ones between underscores", "1_" * 2150 + "1"),
        ("4300 ones between underscores", "1_" * 4299 + "1"),
        ("4301 ones between underscores", "1_" * 4300 + "1"),
        ("2200 accented letters (4400 bytes)", "é" * 2200),
        ("4301 letters", "a" * 4301),
    ]
    return [(f"max_turn_s: {name}", {**required, "max_turn_s": value}) for name, value in turns]


def speech_settings() -> list[Case]:
    required = SETTINGS
    view_fields = {"source": "saved", "missing": [], "pending": []}
    missing = [
        (f"missing {field}", {k: v for k, v in required.items() if k != field})
        for field in required
    ]
    return [
        ("valid: the defaults", required),
        (
            "valid: the Python api test's round trip",
            {
                **required,
                "stt_model": "Systran/faster-whisper-small.en",
                "tts_speed": 1.1,
                "max_turn_s": 180,
            },
        ),
        ("valid: whisper.cpp", {**required, "stt_engine": "whispercpp"}),
        ("valid: both lowest", {**required, "tts_speed": 0.7, "max_turn_s": 30}),
        ("valid: both highest", {**required, "tts_speed": 1.3, "max_turn_s": 300}),
        ("valid: keys in another order", dict(reversed(list(required.items())))),
        *_string_cases("stt_model", required),
        *_engine_cases(required),
        *_string_cases("stt_gpu_model", required),
        *_string_cases("tts_model", required),
        *_string_cases("tts_voice", required),
        *_speed_cases("tts_speed", required),
        *_turn_cases(required),
        *missing,
        ("an empty object", {}),
        ("the view sent back (source, missing, pending)", {**required, **view_fields}),
        ("an extra field", {**required, "language": "en"}),
        ("two extra fields, reported in input order", {"zz": 1, **required, "aa": 2}),
        ("an extra key in another case", {**required, "TTS_SPEED": 1.0}),
        ("only extra fields", {"speed": 1.0, "voice": "af_heart"}),
        (
            "several at once",
            {
                "zz": 1,
                "stt_model": None,
                "stt_engine": "gpu",
                "tts_voice": 5,
                "tts_speed": 2,
                "max_turn_s": 10.5,
                "extra": True,
            },
        ),
        (
            "every field wrong",
            {
                "stt_model": 1,
                "stt_engine": None,
                "stt_gpu_model": [],
                "tts_model": {},
                "tts_voice": False,
                "tts_speed": "fast",
                "max_turn_s": "long",
            },
        ),
        *NOT_OBJECTS,
    ]


def download_request() -> list[Case]:
    flags: list[Case] = [
        ("true", True),
        ("false", False),
        ("the string true", "true"),
        ("the string yes", "yes"),
        ("the string On", "On"),
        ("the string off", "off"),
        ("the string 0", "0"),
        ("the string t", "t"),
        ("the integer 1", 1),
        ("the integer 0", 0),
        ("the float 1.0", 1.0),
        ("the float 0.0", 0.0),
        ("the integer 2", 2),
        ("the integer -1", -1),
        ("the float 0.5", 0.5),
        ("the float 2.0", 2.0),
        ("the float 1e300", 1e300),
        ("the largest i64", 9223372036854775807),
        ("the string maybe", "maybe"),
        ("an empty string", ""),
        ("a padded string", " true"),
        ("null", None),
        ("a list", [True]),
        ("an object", {"activate": True}),
        ("the string TRUE", "TRUE"),
        ("a string with a trailing space", "Yes "),
        ("the string 1.0", "1.0"),
        ("the string ON", "ON"),
        ("the string oFf", "oFf"),
        ("the string Y", "Y"),
        ("the string N", "N"),
        ("a string with a trailing newline", "yes\n"),
        ("a dotted capital I", chr(0x130)),
        ("t and a dotless i", "t" + chr(0x131)),
        ("the largest u64", 18446744073709551615),
        ("negative zero", -0.0),
    ]
    return [
        ("valid: an empty object (the Python api test's body)", {}),
        *[(f"activate: {name}", {"activate": flag}) for name, flag in flags],
        ("an extra field", {"activate": True, "key": "whisper-small-en"}),
        ("only an extra field", {"model": "whisper-small-en"}),
        ("two extra fields, reported in input order", {"zz": 1, "activate": False, "aa": 2}),
        ("a wrong flag and an extra field", {"activate": "maybe", "now": True}),
        *NOT_OBJECTS,
    ]


def voice_preview() -> list[Case]:
    required = {**PREVIEW, "speed": 1.0}
    return [
        ("valid: the Python api test's body", required),
        ("valid: the speech service test's body", {**required, "voice": "alba", "speed": 0.8}),
        ("valid: keys in another order", {"speed": 0.95, "voice": "bf_emma", "model": "kokoro"}),
        *_string_cases("model", required),
        *_string_cases("voice", required),
        *_speed_cases("speed", PREVIEW),
        ("missing model", {"voice": "af_heart", "speed": 1.0}),
        ("missing voice", {"model": "kokoro", "speed": 1.0}),
        ("missing speed", PREVIEW),
        ("an empty object", {}),
        ("an extra field", {**required, "text": "Hello"}),
        ("two extra fields, reported in input order", {"zz": 1, **required, "aa": 2}),
        ("several at once", {"zz": 1, "model": None, "speed": 9, "extra": "x"}),
        *NOT_OBJECTS,
    ]


SPEECH_BODIES: dict[str, tuple[type[BaseModel], list[Case]]] = {
    "SpeechSettings": (SpeechSettings, speech_settings()),
    "DownloadRequest": (DownloadRequest, download_request()),
    "VoicePreview": (VoicePreview, voice_preview()),
}


def _check_readable(value: Any, where: str) -> None:
    """`serde_json` (without arbitrary precision) reads an integer past 64 bits as a float, and
    reads no NaN or infinity: such an input would not reach the Rust validator as Python saw
    it."""
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return
    if isinstance(value, int):
        assert -(2**63) <= value < 2**64, f"{where}: {value} does not fit 64 bits"
    elif isinstance(value, float):
        assert value == value, f"{where}: {value} is NaN"
        assert abs(value) != float("inf"), f"{where}: {value} is infinite"
    elif isinstance(value, list):
        for item in value:
            _check_readable(item, where)
    else:
        for item in value.values():
            _check_readable(item, where)


def record_body(model: type[BaseModel], name: str, value: Any) -> dict[str, Any]:
    # A round trip through JSON text: the api reads `json.loads` of the request.
    body = json.loads(json.dumps(value))
    _check_readable(body, name)
    case: dict[str, Any] = {"name": name, "input": body}
    try:
        validated = TypeAdapter(model).validate_python(body, from_attributes=True)
    except ValidationError as error:
        case["errors"] = [
            {"loc": list(issue["loc"]), "msg": issue["msg"], "type": issue["type"]}
            for issue in error.errors(include_url=False)
        ]
    else:
        case["ok"] = validated.model_dump(mode="json")
    return case


# ---------------------------------------------------------------- client events (text frames)

type Part = tuple[str, int] | tuple[str, int, str]
"""`(piece, count)`, or `(template, count, "numbered")` with `{i}` counting from 0."""
type Frame = str | list[Part]
"""A frame, whole or as parts."""
type FrameCase = tuple[str, Frame]


def ev(**fields: Any) -> str:
    """A frame of these fields, as `json.dumps` writes it (non-ASCII kept)."""
    return json.dumps(fields, ensure_ascii=False)


def extra(literal: str) -> str:
    """A `session.end` with one extra field `x` written as `literal`: its error shows how
    pydantic prints the value (`input_value`, `input_type`)."""
    return '{"type":"session.end","x":' + literal + "}"


def extra_text(text: str) -> str:
    return extra(json.dumps(text, ensure_ascii=False))


BS2 = chr(92)
"""One backslash in a frame."""
ESCAPE = BS2 + "u"
"""The start of a JSON unicode escape, kept out of the source as text."""

DIGITS = "1" * 4300
"""The longest integer pydantic-core's JSON parser reads, in characters."""
NEGATIVE = "-" + DIGITS
"""One character too long for that parser: its limit counts the minus sign."""


def nested_lists(depth: int, inner: str = "") -> str:
    return "[" * depth + inner + "]" * depth


def nested_objects(depth: int, inner: str = "1") -> str:
    return '{"a":' * depth + inner + "}" * depth


VALID: list[FrameCase] = [
    ("session.start with its defaults", ev(type="session.start")),
    (
        "session.start with every field",
        ev(type="session.start", v=1, topic="Travel plans", speak=True),
    ),
    ("session.start with a null topic", ev(type="session.start", topic=None, speak=False)),
    ("session.start with an empty topic", ev(type="session.start", topic="")),
    ("session.start with a topic of 200 characters", ev(type="session.start", topic="t" * 200)),
    (
        "session.start with a topic of 200 emoji (code points, not UTF-16 units)",
        ev(type="session.start", topic="\U0001f600" * 200),
    ),
    (
        "session.start with a topic of 100 letters and 100 combining accents",
        ev(type="session.start", topic="e\u0301" * 100),
    ),
    (
        "session.update (the Python test)",
        '{"type": "session.update", "v": 1, "speak": true}',
    ),
    ("session.update silencing the voice", ev(type="session.update", speak=False)),
    ("input.text (the Python test)", '{"type": "input.text", "v": 1, "text": "Hi"}'),
    ("input.text (the ws api test)", ev(type="input.text", v=1, text="Hi")),
    ("input.text of one character", ev(type="input.text", text="a")),
    ("input.text of one space (not stripped)", ev(type="input.text", text=" ")),
    ("input.text of 4000 characters", ev(type="input.text", text="w" * 4000)),
    (
        "input.text of 4000 emoji (code points, not UTF-16 units)",
        ev(type="input.text", text="\U0001f600" * 4000),
    ),
    (
        "input.text with non-ASCII, quotes and escapes",
        ev(type="input.text", text='¿Qué tal? 你好 "quoted" \\ back\nline\ttab'),
    ),
    (
        "input.text with every short escape and unicode escapes",
        r'{"type":"input.text","text":"a\/b \u00e9 \b\f\n\r\t \"q\" \\"}',
    ),
    (
        "input.text with an escaped surrogate pair",
        r'{"type":"input.text","text":"\ud83d\ude00"}',
    ),
    (
        "input.text with an escaped NUL",
        r'{"type":"input.text","text":"a\u0000b"}',
    ),
    (
        "input.text with a raw line separator and DEL",
        '{"type":"input.text","text":"a\u2028b\u007fc"}',
    ),
    ("input.commit", ev(type="input.commit", v=1)),
    ("input.commit without v", ev(type="input.commit")),
    ("input.interrupt", ev(type="input.interrupt", v=1)),
    ("input.interrupt without v", ev(type="input.interrupt")),
    ("session.end", ev(type="session.end", v=1)),
    ("session.end (the ws api test)", json.dumps({"type": "session.end", "v": 1})),
    ("the type last", '{"v":1,"text":"Hi","type":"input.text"}'),
    (
        "white space around and inside the JSON",
        ' \t\r\n{ "type" : "session.end" ,\n "v" : 1 }\r\n ',
    ),
    ("a repeated key keeps its last value", '{"type":"input.text","text":"a","text":"b"}'),
    (
        "a repeated type keeps its last value",
        '{"type":"input.commit","type":"input.text","text":"b"}',
    ),
    (
        "a repeated v keeps its last value",
        '{"type":"input.commit","v":2,"v":1}',
    ),
    ("the type key written with an escape", '{"t' + ESCAPE + '0079pe":"session.end"}'),
    ("the type written with an escape", '{"type":"session' + ESCAPE + '002eend"}'),
    ("a text that looks like a long negative number", ev(type="input.text", text=NEGATIVE[:4000])),
]

VERSIONS: list[FrameCase] = [
    ("v 2 (the Python test)", '{"type": "input.text", "v": 2, "text": "Hi"}'),
    ("v 2 on session.start", ev(type="session.start", v=2)),
    ("v 0", ev(type="input.commit", v=0)),
    ("v -1", ev(type="input.commit", v=-1)),
    ("v -0 is 0", '{"type":"input.commit","v":-0}'),
    ("v as the string 1", ev(type="input.commit", v="1")),
    ("v as an empty string", ev(type="input.commit", v="")),
    ("v null", ev(type="input.commit", v=None)),
    ("v false", ev(type="input.commit", v=False)),
    ("v true reads as 1", ev(type="input.commit", v=True)),
    ("v 1.0 reads as 1", '{"type":"input.commit","v":1.0}'),
    ("v 1e0 reads as 1", '{"type":"input.commit","v":1e0}'),
    ("v 1E0 reads as 1", '{"type":"input.commit","v":1E0}'),
    ("v 10e-1 reads as 1", '{"type":"input.commit","v":10e-1}'),
    ("v 0.1e1 reads as 1", '{"type":"input.commit","v":0.1e1}'),
    ("v 2.0", '{"type":"input.commit","v":2.0}'),
    ("v 1e1", '{"type":"input.commit","v":1e1}'),
    ("v 1.5", '{"type":"input.commit","v":1.5}'),
    ("v -0.0", '{"type":"input.commit","v":-0.0}'),
    ("v just above 1", '{"type":"input.commit","v":1.0000000000000002}'),
    ("v just below 1", '{"type":"input.commit","v":0.9999999999999999}'),
    ("v 1e300", '{"type":"input.commit","v":1e300}'),
    ("v 999999999999999999 (18 digits)", '{"type":"input.commit","v":999999999999999999}'),
    ("v 1000000000000000000 (19 digits)", '{"type":"input.commit","v":1000000000000000000}'),
    ("v the largest i64", '{"type":"input.commit","v":9223372036854775807}'),
    ("v one past the largest i64", '{"type":"input.commit","v":9223372036854775808}'),
    ("v the largest u64", '{"type":"input.commit","v":18446744073709551615}'),
    ("v past 64 bits", '{"type":"input.commit","v":100000000000000000000000000000}'),
    ("v the smallest i64", '{"type":"input.commit","v":-9223372036854775808}'),
    ("v one below the smallest i64", '{"type":"input.commit","v":-9223372036854775809}'),
    ("v of 4300 digits", '{"type":"input.commit","v":' + DIGITS + "}"),
    ("v of a minus and 4299 digits", '{"type":"input.commit","v":-' + DIGITS[1:] + "}"),
    ("v as a list", ev(type="input.commit", v=[1])),
    ("v as an object", ev(type="input.commit", v={})),
]

TAGS: list[FrameCase] = [
    ("an unknown type (the Python test)", '{"type": "input.audio", "v": 1}'),
    ("an unknown type (the ws api test)", '{"type": "dance", "v": 1}'),
    ("a server event's type", ev(type="session.ready", v=1)),
    ("the type in another case", ev(type="Input.Text", text="Hi")),
    ("the type with a space before it", ev(type=" input.text", text="Hi")),
    ("an empty type", ev(type="")),
    ("a type with a quote", ev(type="it's")),
    ("a type with a line break", ev(type="a\nb")),
    ("a type with non-ASCII", ev(type="entrée")),
    ("a null type", ev(type=None)),
    ("a true type", ev(type=True)),
    ("an integer type", ev(type=5)),
    ("a float type", '{"type":1.5}'),
    ("a float type with an exponent", '{"type":1e300}'),
    ("a negative zero type", '{"type":-0.0}'),
    ("a big integer type", '{"type":100000000000000000000}'),
    ("a list type", ev(type=["input.text"])),
    ("an object type", ev(type={"a": 1})),
    ("a missing type", ev(v=1)),
    ("a missing type with an event's fields", ev(v=1, text="Hi")),
    ("an empty object", "{}"),
    ("a type key in another case", ev(Type="input.text", text="Hi")),
    ("a repeated type ending unknown", '{"type":"nope","a":1,"type":"nope2"}'),
    ("a repeated type ending known", '{"type":"nope","type":"session.end"}'),
]

FIELDS: list[FrameCase] = [
    (
        "input.text with an empty text (the Python test)",
        '{"type": "input.text", "v": 1, "text": ""}',
    ),
    ("input.text without text", ev(type="input.text", v=1)),
    ("session.update without speak", ev(type="session.update", v=1)),
    ("input.text of 4001 characters", ev(type="input.text", text="w" * 4001)),
    ("input.text of 4001 emoji", ev(type="input.text", text="\U0001f600" * 4001)),
    ("text as an integer", ev(type="input.text", text=5)),
    ("text as a float", '{"type":"input.text","text":2.5}'),
    ("text null", ev(type="input.text", text=None)),
    ("text true", ev(type="input.text", text=True)),
    ("text as a list", ev(type="input.text", text=["Hi"])),
    ("text as an object", ev(type="input.text", text={"en": "Hi"})),
    ("text NaN", '{"type":"input.text","text":NaN}'),
    ("text Infinity", '{"type":"input.text","text":Infinity}'),
    ("text -Infinity", '{"type":"input.text","text":-Infinity}'),
    ("topic of 201 characters", ev(type="session.start", topic="t" * 201)),
    ("topic of 201 emoji", ev(type="session.start", topic="\U0001f600" * 201)),
    ("topic as an integer", ev(type="session.start", topic=5)),
    ("topic false", ev(type="session.start", topic=False)),
    ("topic as a list", ev(type="session.start", topic=["travel"])),
    ("speak 'yes' reads as true", ev(type="session.update", speak="yes")),
    ("speak 'on' reads as true", ev(type="session.update", speak="on")),
    ("speak 'OFF' reads as false", ev(type="session.update", speak="OFF")),
    ("speak 't' reads as true", ev(type="session.update", speak="t")),
    ("speak 'F' reads as false", ev(type="session.update", speak="F")),
    ("speak '1' reads as true", ev(type="session.update", speak="1")),
    ("speak '0' reads as false", ev(type="session.update", speak="0")),
    ("speak 1 reads as true", ev(type="session.update", speak=1)),
    ("speak 0 reads as false", ev(type="session.update", speak=0)),
    ("speak -0 reads as false", '{"type":"session.update","speak":-0}'),
    ("speak 1.0 reads as true", '{"type":"session.update","speak":1.0}'),
    ("speak 0.0 reads as false", '{"type":"session.update","speak":0.0}'),
    ("speak -0.0 reads as false", '{"type":"session.update","speak":-0.0}'),
    ("speak 1e0 reads as true", '{"type":"session.update","speak":1e0}'),
    ("speak 'yes' on session.start", ev(type="session.start", speak="yes")),
    ("speak 2", ev(type="session.update", speak=2)),
    ("speak -1", ev(type="session.update", speak=-1)),
    ("speak 2.0", '{"type":"session.update","speak":2.0}'),
    ("speak 1e1", '{"type":"session.update","speak":1e1}'),
    ("speak 0.5", '{"type":"session.update","speak":0.5}'),
    ("speak 1e300", '{"type":"session.update","speak":1e300}'),
    (
        "speak 999999999999999999 (18 digits)",
        '{"type":"session.update","speak":999999999999999999}',
    ),
    (
        "speak 1000000000000000000 (19 digits)",
        '{"type":"session.update","speak":1000000000000000000}',
    ),
    (
        "speak -1000000000000000000 (19 digits)",
        '{"type":"session.update","speak":-1000000000000000000}',
    ),
    ("speak the largest i64", '{"type":"session.update","speak":9223372036854775807}'),
    (
        "speak -999999999999999999 (18 digits and a sign)",
        '{"type":"session.update","speak":-999999999999999999}',
    ),
    (
        "speak -99999999999999999 (17 digits and a sign)",
        '{"type":"session.update","speak":-99999999999999999}',
    ),
    ("speak 4300 digits", '{"type":"session.update","speak":' + DIGITS + "}"),
    ("speak the float 1e18", '{"type":"session.update","speak":1e18}'),
    ("speak the float 9.2e18", '{"type":"session.update","speak":9.2e18}'),
    ("speak the float -9.2e18", '{"type":"session.update","speak":-9.2e18}'),
    ("speak the float 2^63", '{"type":"session.update","speak":9.223372036854776e18}'),
    ("speak -1.0", '{"type":"session.update","speak":-1.0}'),
    ("speak just above 1.0", '{"type":"session.update","speak":1.0000000000000002}'),
    ("speak NaN", '{"type":"session.update","speak":NaN}'),
    ("speak Infinity", '{"type":"session.update","speak":Infinity}'),
    ("speak -Infinity", '{"type":"session.update","speak":-Infinity}'),
    ("speak past 64 bits", '{"type":"session.update","speak":100000000000000000000}'),
    ("speak 'maybe'", ev(type="session.update", speak="maybe")),
    ("speak ''", ev(type="session.update", speak="")),
    ("speak ' true'", ev(type="session.update", speak=" true")),
    ("speak null", ev(type="session.update", speak=None)),
    ("speak as a list", ev(type="session.update", speak=[])),
    ("speak as an object", ev(type="session.update", speak={})),
    (
        "several problems: the extras first (JSON mode), then the fields in their order",
        '{"extra":1,"type":"input.text","text":"","v":2}',
    ),
    (
        "extras around the fields: the extras first, in input order",
        '{"zz":1,"type":"input.text","text":"","aa":2,"v":2}',
    ),
    ("a missing field and an extra field", ev(type="input.text", x="Hi")),
    (
        "a repeated field keeps its last value, valid after invalid",
        '{"type":"input.text","text":"","text":"ok"}',
    ),
    (
        "a repeated field keeps its last value, invalid after valid",
        '{"type":"input.text","text":"ok","text":""}',
    ),
    (
        "a missing field of a long event (its input is cut)",
        ev(type="input.text", note="n" * 100),
    ),
    (
        "every field of session.start wrong",
        ev(type="session.start", v="1", topic=1, speak="maybe"),
    ),
]

EXTRAS: list[FrameCase] = [
    ("an extra field (the Python test)", '{"type": "session.start", "v": 1, "extra": true}'),
    ("two extra fields in input order", ev(zz=1, type="session.end", aa=2)),
    ("three extra fields", ev(type="input.commit", a=1, b=2, c=3)),
    ("an extra field on session.update", ev(type="session.update", speak=True, x=1)),
    ("an extra field on input.text", ev(type="input.text", text="Hi", x=1)),
    ("an extra field on input.interrupt", ev(type="input.interrupt", x=1)),
    ("a server event's field on a client event", ev(type="input.text", text="Hi", turn_id="t1")),
    ("an extra key with a dot", ev(type="session.end", **{"a.b": 1})),
    ("an empty extra key", ev(type="session.end", **{"": 2})),
    ("an extra key with a backtick", ev(type="session.end", **{"a`b": 3})),
    ("an extra key with a space and non-ASCII", ev(type="session.end", **{"clé x": 4})),
    ("an extra key with a line break", ev(type="session.end", **{"a\nb": 5})),
    ("an extra key that is only a dot", ev(type="session.end", **{".": 6})),
    ("the type key in another case is extra", ev(type="session.end", TYPE="session.end")),
    ("a repeated extra key is reported each time", '{"type":"session.end","x":1,"x":2}'),
    ("an extra key with an escaped dot", '{"type":"session.end","a' + ESCAPE + '002eb":1}'),
    (
        "an extra key of 100 characters (a location is never cut)",
        ev(type="session.end", **{"k" * 100: 1}),
    ),
    ("an extra key with a backtick and a dot", ev(type="session.end", **{"a`.b": 1})),
    ("an extra key escaping a NUL", '{"type":"session.end","' + ESCAPE + '0000":1}'),
    (
        "a repeated extra key with another between",
        '{"type":"session.end","x":1,"y":0,"x":2}',
    ),
    (
        "a repeated field around an extra, and a missing one",
        '{"type":"input.text","v":2,"x":1,"v":1}',
    ),
]

REPRS: list[FrameCase] = [
    ("a short string", extra_text("hello")),
    ("a string with a single quote", extra_text("it's")),
    ("a string with both quotes", extra_text("both ' and \"")),
    ("a string with a double quote", extra_text('"dq')),
    ("a string with a backslash", extra_text("back\\slash")),
    ("a string with a tab and a newline", extra_text("tab\there\n")),
    ("a string with a carriage return", extra_text("a\rb")),
    ("a string with C0 controls and DEL", extra_text("\x00\x07\x1b[31m\x7f")),
    ("a string with C1 controls", extra_text("\x85\x9f")),
    ("a string with a no-break space", extra_text("a\u00a0b")),
    ("a string with a soft hyphen", extra_text("a\u00adb")),
    ("a string with separators", extra_text("\u2028\u2029\u3000")),
    ("a string with format characters", extra_text("\u200b\u200e\u2066\ufeff")),
    ("a string with private use characters", extra_text("\ue000\U000f0000")),
    ("a string with a combining accent", extra_text("e\u0301")),
    ("a string with Latin letters past ASCII", extra_text("ÿĀ")),
    ("a string with emoji", extra_text("\U0001f600 emoji ❤\ufe0f")),
    ("a string with CJK", extra_text("你好\uff0c世界")),
    ("a string of 48 characters (50 printed, kept whole)", extra_text("a" * 48)),
    ("a string of 49 characters (51 printed, cut)", extra_text("a" * 49)),
    ("a string of 60 accented letters (cut on bytes)", extra_text("é" * 60)),
    ("a letter then accented letters (the start cut inside one)", extra_text("a" + "é" * 30)),
    ("accented letters then a letter", extra_text("é" * 30 + "a")),
    ("a letter, an accent, then more", extra_text("aé" + "é" * 30)),
    ("60 emoji (cut on bytes)", extra_text("\U0001f600" * 60)),
    ("a letter then emoji", extra_text("a" + "\U0001f600" * 30)),
    ("two letters then emoji", extra_text("ab" + "\U0001f600" * 30)),
    ("emoji then a letter", extra_text("\U0001f600" * 30 + "a")),
    ("emoji then two letters", extra_text("\U0001f600" * 30 + "ab")),
    ("letters and combining accents", extra_text("e\u0301" * 30)),
    ("40 newlines (escapes cut in the middle)", extra_text("\n" * 40)),
    ("60 backslashes", extra_text("\\" * 60)),
    ("a string of quotes, cut", extra_text("'" * 60)),
    ("zero", extra("0")),
    ("negative zero integer", extra("-0")),
    ("a negative integer", extra("-42")),
    ("the largest i64", extra("9223372036854775807")),
    ("the largest u64", extra("18446744073709551615")),
    ("an integer past 64 bits", extra("100000000000000000000000000000")),
    ("an integer of 60 digits (cut)", extra("7" * 60)),
    ("a float", extra("2.5")),
    ("a float with a trailing zero", extra("2.50")),
    ("one tenth", extra("0.1")),
    ("a whole float", extra("100.0")),
    ("an exponent that reads as a whole float", extra("1E2")),
    ("1e15", extra("1e15")),
    ("1e16", extra("1e16")),
    ("1e-4", extra("1e-4")),
    ("1e-5", extra("1e-5")),
    ("a float with many digits", extra("123456789.123456789")),
    ("negative zero float", extra("-0.0")),
    ("the smallest positive float", extra("5e-324")),
    ("the largest float", extra("1.7976931348623157e308")),
    ("a float that overflows", extra("1e400")),
    ("a negative float that overflows", extra("-1e400")),
    ("a float that underflows", extra("1e-400")),
    ("NaN", extra("NaN")),
    ("Infinity", extra("Infinity")),
    ("-Infinity", extra("-Infinity")),
    ("true", extra("true")),
    ("false", extra("false")),
    ("null", extra("null")),
    ("an empty list", extra("[]")),
    ("an empty object", extra("{}")),
    ("a list of mixed values", extra('[1, 2.5, null, true, "s"]')),
    ("a nested object", extra('{"a": {"b": [], "c": {}}}')),
    ("an object with quotes in its keys and values", extra('{"it\'s": "say \\"hi\\"", "k": "\'"}')),
    ("an object with a repeated key", extra('{"a": 1, "b": 2, "a": 3}')),
    ("a long list (cut)", extra("[" + ", ".join(["1"] * 40) + "]")),
    ("a long object (cut)", extra(json.dumps({f"key{i}": i for i in range(10)}))),
    ("a list of floats", extra("[1e16, 0.1, -0.0, 1e400]")),
    ("2^53 + 1 as an integer", extra("9007199254740993")),
    ("2^53 + 1 as a float (rounds to even)", extra("9007199254740993.0")),
    ("half the smallest float (rounds to zero)", extra("2.4703282292062327e-324")),
    ("just over half the smallest float", extra("2.4703282292062328e-324")),
    ("just under the overflow", extra("1.7976931348623158e308")),
    ("just over the overflow", extra("1.7976931348623159e308")),
    ("1e23", extra("1e23")),
    ("a large float with 15 digits", extra("8.98846567431158e307")),
    ("one tenth with its binary digits", extra("0.1000000000000000055511151231257827")),
    ("the smallest normal float, rounded", extra("2.2250738585072011e-308")),
    ("a negative float that underflows", extra("-1e-400")),
    ("an exponent of 20 digits", extra("1e99999999999999999999")),
    ("one and 400 zeros then a one", extra("1." + "0" * 400 + "1")),
    ("400 zeros after the point then a one", extra("0." + "0" * 400 + "1")),
    ("a float with 30 integer digits", extra("123456789012345678901234567890.5")),
    ("4.35e-5", extra("4.35e-5")),
    ("negative zero with an exponent", extra("-0.0e0")),
    ("1E-7", extra("1E-7")),
    ("0.00001", extra("0.00001")),
    ("1e17 written out", extra("99999999999999999.0")),
    ("just below 1e16", extra("9999999999999998.0")),
    ("a float of 4300 integer digits then a fraction", extra(DIGITS + ".5")),
    ("a minus and 4299 digits then a fraction", extra("-" + DIGITS[1:] + ".5")),
    ("a long negative exponent", extra("1e-" + "0" * 4300 + "1")),
    ("a long positive exponent", extra("1e+" + "0" * 4300 + "1")),
    ("a long exponent without a sign", extra("1e" + "0" * 4300 + "1")),
    ("a long negative exponent of ones", extra("1e-" + "1" * 4300)),
    ("a fraction then a long negative exponent", extra("1.5e-" + "0" * 4300 + "1")),
    ("an upper-case E and a long negative exponent", extra("1E-" + "0" * 4300 + "1")),
    ("negative zero with 4300 fraction digits", extra("-0." + DIGITS)),
]

BROKEN_JSON: list[FrameCase] = [
    ("an empty frame", ""),
    ("a space", " "),
    ("a line break", "\n"),
    ("a word", "x"),
    ("not JSON at all", "not json"),
    ("Python's None", "None"),
    ("Python's True", "True"),
    ("null cut short", "nul"),
    ("null with a letter too many", "nulll"),
    ("true cut short", "tru"),
    ("an open object", "{"),
    ("an open list", "["),
    ("an open string", '"'),
    ("an unterminated string", '"abc'),
    ("an object with an open key", '{"'),
    ("an object with an unterminated key", '{"a'),
    ("an object without a colon", '{"a"'),
    ("an object without a value", '{"a":'),
    ("an object without its end", '{"a":1'),
    ("an object ending in a comma", '{"a":1,'),
    ("a space instead of a colon", '{"a" 1}'),
    ("an unquoted key", "{a:1}"),
    ("a number as a key", "{1:1}"),
    ("single quotes", "{'type': 'session.end'}"),
    ("no comma between members", '{"a":1 "b":2}'),
    ("no comma between items", "[1 2]"),
    ("a trailing comma in a list", "[1,]"),
    ("a leading comma in a list", "[,1]"),
    ("only a comma in an object", "{,}"),
    ("a trailing comma in an event", '{"type":"session.end",}'),
    ("a leading zero", "01"),
    ("two zeros", "00"),
    ("four zeros as a value", '{"type":"session.update","speak":0000}'),
    ("a negative leading zero", "-01"),
    ("a trailing dot", "1."),
    ("a leading dot", ".5"),
    ("a lone minus", "-"),
    ("a plus sign", "+1"),
    ("an incomplete exponent", "1e"),
    ("an incomplete signed exponent", "1e+"),
    ("hexadecimal", "0x10"),
    ("an invalid escape", r'"\x"'),
    ("a short unicode escape", r'"\u12"'),
    ("a unicode escape with a letter past f", r'"\u12g4"'),
    ("a raw tab in a string", '"a\tb"'),
    ("a raw line break in a string", '"a\nb"'),
    ("a raw NUL in a string", '"\x00"'),
    ("a raw unit separator in a string", '"\x1f"'),
    ("a lone high surrogate escape at the end", r'"\ud800"'),
    ("a lone high surrogate escape before a letter", r'"\ud800x"'),
    ("a lone low surrogate escape", r'"\udc00"'),
    ("a high surrogate escape before a non-surrogate escape", r'"\ud800\u0041"'),
    ("two high surrogate escapes", r'"\ud800\ud800"'),
    (
        "a lone surrogate escape in a text",
        r'{"type":"input.text","text":"\ud800"}',
    ),
    ("a lone surrogate escape in a key", r'{"\ud800":1}'),
    (
        "an error after an accented letter (columns count bytes)",
        '{"type":"input.text","text":"é" x}',
    ),
    (
        "an error after an emoji (columns count bytes)",
        '{"type":"input.text","text":"\U0001f600" x}',
    ),
    (
        "an error on the third line",
        '{"type":\n"input.text",\n"text": x}',
    ),
    ("an error after a carriage return", '{"type":"session.end",\r x}'),
    ("a byte-order mark", "\ufeff{}"),
    ("a no-break space before the event", "\u00a0{}"),
    ("a comment", "/* c */ {}"),
    ("a line separator between tokens", '{"type":' + chr(0x2028) + '"session.end"}'),
    ("a form feed between tokens", "{" + chr(12) + '"type":"session.end"}'),
    ("a vertical tab between tokens", "{" + chr(11) + '"type":"session.end"}'),
    ("a raw NUL alone", chr(0)),
    ("nan alone", "nan"),
    ("-NaN", "-NaN"),
    ("+Infinity", "+Infinity"),
    ("Infinity then a letter", "Infinityx"),
    ("NaN then a digit in a list", "[NaN1]"),
    ("Infinity cut short", "Infinit"),
    ("-Infinity cut short", "-Infinit"),
    ("a minus and I", "-I"),
    ("N alone", "N"),
    ("false cut short", "fals"),
    ("false then a letter", "falsy"),
    ("null then a letter", "nulx"),
    ("true with a letter before", "ttrue"),
    ("a number then a letter", "[1x]"),
    ("a number, a dot and a letter", "[1.x]"),
    ("a number, an e and a letter", "[1ex]"),
    ("a minus and a letter", "[-x]"),
    ("a minus and a dot", "[-.5]"),
    ("two minuses", "[--1]"),
    ("zero and an exponent", "[0e5]"),
    ("zero, a point and an exponent of zero", "[0.0e-0]"),
    ("a negative float that overflows in a list", "[-1e400]"),
    (
        "every escape before an error",
        '{"type":"input.text","text":"'
        + BS2
        + '"'
        + BS2
        + BS2
        + BS2
        + "/"
        + BS2
        + "b"
        + BS2
        + "f"
        + BS2
        + "n"
        + BS2
        + "r"
        + BS2
        + "t"
        + ESCAPE
        + '0041"} x',
    ),
    ("an error after a long string", extra('"' + "a" * 100 + '" y')),
    ("only spaces and line breaks", " \n \n "),
    ("100 lists around 100 objects around a value", nested_lists(100, nested_objects(100))),
    ("101 lists around 100 objects around a value", nested_lists(101, nested_objects(100))),
    ("an event with 199 nested lists around a value", extra(nested_lists(199, "1"))),
    ("an event with 200 nested lists around a value", extra(nested_lists(200, "1"))),
    ("250 open lists", "[" * 250),
    ("150 open lists", "[" * 150),
    ("201 open lists", "[" * 201),
    ("200 open lists", "[" * 200),
    ("200 open lists then a comma", "[" * 200 + ","),
    ("true cut short as a value", '{"a":tru}'),
    ("nan as a value", '{"a":nan}'),
    ("-inf as a value", '{"a":-inf}'),
    ("Infinity misspelled", '{"a":Infinty}'),
    ("characters after the event", '{"type":"session.end"} x'),
    ("a brace too many", '{"type":"input.text","text":"a"}}'),
    ("two events in one frame", '{"type":"session.end"}{"type":"session.end"}'),
    ("an event in a list then more", '[{"type":"session.end"}] ['),
    ("201 nested lists with an empty one inside", nested_lists(201)),
    ("202 nested lists with an empty one inside", nested_lists(202)),
    ("200 nested lists around a value", nested_lists(200, "1")),
    ("201 nested lists around a value", nested_lists(201, "1")),
    ("200 nested objects around a value", nested_objects(200)),
    ("201 nested objects around a value", nested_objects(201)),
    ("200 nested objects around an empty object", nested_objects(200, "{}")),
    ("201 nested objects around an empty object", nested_objects(201, "{}")),
    ("200 nested objects around an empty list", nested_objects(200, "[]")),
    ("201 nested objects around an empty list", nested_objects(201, "[]")),
    ("an event with 199 nested lists inside", extra(nested_lists(199))),
    ("an event with 200 nested lists inside", extra(nested_lists(200))),
    ("an integer of 4300 digits", [("1", 4300)]),
    ("an integer of 4301 digits", [("1", 4301)]),
    ("an integer of 4302 digits", [("1", 4302)]),
    ("an integer of 5000 digits", [("1", 5000)]),
    ("a negative integer of 4300 digits", [("-", 1), ("1", 4300)]),
    ("a negative integer of 4301 digits", [("-", 1), ("1", 4301)]),
    (
        "an integer of 4301 digits in an event",
        [('{"type":"session.end","x":', 1), ("1", 4301), ("}", 1)],
    ),
    ("a float of 5000 fraction digits", [("0.", 1), ("1", 5000)]),
    ("a float of 401 integer digits", [("1", 1), ("0", 400), (".5", 1)]),
    ("an exponent of five digits", "1e99999"),
]

NOT_AN_OBJECT: list[FrameCase] = [
    ("an empty list", "[]"),
    ("a list of numbers", "[1,2]"),
    ("a list of an event", '[{"type":"session.end"}]'),
    ("a string", '"hi"'),
    ("an event type as a string", '"session.start"'),
    ("null", "null"),
    ("an integer", "1"),
    ("negative zero", "-0"),
    ("a float", "1.5"),
    ("true", "true"),
    ("false", "false"),
    ("NaN", "NaN"),
    ("Infinity", "Infinity"),
    ("-Infinity", "-Infinity"),
    ("a float that overflows", "1e400"),
    ("a big integer", "123456789012345678901234567890"),
    ("a JSON-encoded event (a string)", json.dumps(ev(type="session.end"))),
    ("a long string (cut)", json.dumps("s" * 100)),
    ("201 nested lists (cut)", nested_lists(201)),
]


def _extra_keys(count: int) -> list[Part]:
    return [('{"type":"session.end"', 1), (',"k{i}":0', count, "numbered"), ("}", 1)]


LARGE: list[FrameCase] = [
    (
        "a text of 1 MB",
        [('{"type":"input.text","text":"', 1), ("a", MB), ('"}', 1)],
    ),
    (
        "a topic of 1 MB of escaped accents",
        [('{"type":"session.start","topic":"', 1), ("\\u00e9", MB // 6), ('"}', 1)],
    ),
    (
        "a text of 1 MB of escaped line breaks",
        [('{"type":"input.text","text":"', 1), ("\\n", MB // 2), ('"}', 1)],
    ),
    (
        "1 MB without its closing quote",
        [('{"type":"input.text","text":"', 1), ("a", MB)],
    ),
    (
        "1 MB of white space before the event",
        [(" ", MB), ('{"type":"session.end"}', 1)],
    ),
    (
        "1 MB of white space after the event",
        [('{"type":"session.end"}', 1), ("\n", MB)],
    ),
    (
        "an extra field of 1 MB",
        [('{"type":"session.end","k":"', 1), ("a", MB), ('"}', 1)],
    ),
    (
        "an unknown type with 1 MB of data",
        [('{"type":"nope","k":"', 1), ("a", MB), ('"}', 1)],
    ),
    (
        "a missing field in 1 MB",
        [('{"type":"input.text","k":"', 1), ("a", MB), ('"}', 1)],
    ),
    (
        "an extra list of 200,000 numbers",
        [('{"type":"session.end","k":[', 1), ("1,", 199_999), ("1]}", 1)],
    ),
    ("a string of 1 MB", [('"', 1), ("a", MB), ('"', 1)]),
    ("1 MB of open lists", [("[", MB)]),
    ("1 MB of open objects", [('{"a":', MB // 5)]),
    ("an integer of 1 MB of digits", [("1", MB)]),
    ("1 MB of letters", [("a", MB)]),
    ("100,000 extra keys", _extra_keys(100_000)),
]

LONG_NUMBERS: list[FrameCase] = [
    ("a minus and 4300 digits", NEGATIVE),
    ("a minus and 4299 digits", "-" + DIGITS[1:]),
    ("a minus and 4301 digits", NEGATIVE + "1"),
    (
        "in an event, after earlier content, on a later line",
        '{"type":"session.end",\n"a":[1,2,"x"],\n  "x":' + NEGATIVE + "}",
    ),
    ("on the third line after CRLF", '{"type":"session.end",\r\n"a":1,\r\n"x":' + NEGATIVE + "}"),
    (
        "after non-ASCII text (columns count bytes)",
        ev(type="session.end", é="ü")[:-1] + ',"x":' + NEGATIVE + "}",
    ),
    ("after white space and a line break", "[  \n " + NEGATIVE + "]"),
    ("inside a string (not a number)", extra('"' + NEGATIVE + '"')),
    ("inside a string after an escaped quote", extra('"' + BS2 + '"' + NEGATIVE + '"')),
    (
        "after a string ending in a backslash",
        '{"type":"session.end","y":"' + BS2 + BS2 + '","x":' + NEGATIVE + "}",
    ),
    ("after a string holding the same number", '["' + NEGATIVE + '", ' + NEGATIVE + "]"),
    (
        "after a string ending in an escaped backslash and a short negative",
        '["a' + BS2 + BS2 + '", -1, ' + NEGATIVE + "]",
    ),
    ("after a short negative number", "[-1," + NEGATIVE + "]"),
    ("as a key", "{" + NEGATIVE + ":1}"),
    ("then a fraction", extra(NEGATIVE + ".5")),
    ("then an exponent", extra(NEGATIVE + "e5")),
    ("then a dot", extra(NEGATIVE + ".")),
    ("then an e", extra(NEGATIVE + "e")),
    ("then a dot and a letter", extra(NEGATIVE + ".x")),
    ("4301 digits then a fraction", extra(DIGITS + "1.5")),
    ("4301 digits then an exponent", extra(DIGITS + "1e5")),
    ("4301 digits then a dot", extra(DIGITS + "1.")),
    ("a minus, a zero and 4300 digits", extra("-0" + DIGITS)),
    ("a minus and 4300 zeros", extra("-" + "0" * 4300)),
    ("then a syntax error", "[" + NEGATIVE + ", x]"),
    ("a minus and 4299 digits then a syntax error", "[-" + DIGITS[1:] + ", x]"),
    ("after a syntax error", "[x, " + NEGATIVE + "]"),
    ("then the nesting limit", "[" + NEGATIVE + "," + nested_lists(300) + "]"),
    ("after the nesting limit", "[" + nested_lists(300) + "," + NEGATIVE + "]"),
    ("then trailing characters", NEGATIVE + " x"),
    ("then 4301 digits", "[" + NEGATIVE + "," + DIGITS + "1]"),
    ("after 4301 digits", "[" + DIGITS + "1," + NEGATIVE + "]"),
    ("then a lone surrogate escape", "[" + NEGATIVE + ',"' + ESCAPE + 'd800"]'),
    ("then the end of the frame", "[" + NEGATIVE),
    ("then the end of an event", '{"type":"session.end","x":' + NEGATIVE),
    ("then a trailing comma", "[" + NEGATIVE + ",]"),
    ("then a missing colon", '{"a":' + NEGATIVE + ',"b" 1}'),
    ("then a raw tab in a string", "[" + NEGATIVE + ',"a' + chr(9) + 'b"]'),
    ("then an invalid escape", "[" + NEGATIVE + ',"' + BS2 + 'x"]'),
    ("inside a nested list, then a syntax error", "[[" + NEGATIVE + "], x]"),
]

CLIENT_SECTIONS: dict[str, list[FrameCase]] = {
    "valid": VALID,
    "versions": VERSIONS,
    "tags": TAGS,
    "fields": FIELDS,
    "extras": EXTRAS,
    "reprs": REPRS,
    "broken_json": BROKEN_JSON,
    "long_numbers": LONG_NUMBERS,
    "not_an_object": NOT_AN_OBJECT,
    "large": LARGE,
}


RUN_MIN = 16
"""A run of one character at least this long becomes a part of its own."""


def _compress(text: str) -> list[Part]:
    """`text` as parts: runs of one character, and the text between them."""
    parts: list[Part] = []
    literal: list[str] = []
    index = 0
    while index < len(text):
        end = index
        while end < len(text) and text[end] == text[index]:
            end += 1
        if end - index >= RUN_MIN:
            if literal:
                parts.append(("".join(literal), 1))
                literal = []
            parts.append((text[index], end - index))
        else:
            literal.append(text[index:end])
        index = end
    if literal:
        parts.append(("".join(literal), 1))
    return parts


def _expand(part: Part) -> str:
    match part:
        case (piece, count):
            return piece * count
        case (template, count, "numbered"):
            return "".join(template.replace("{i}", str(i)) for i in range(count))
    raise AssertionError(f"not a part: {part}")


def _text(frame: Frame) -> str:
    if isinstance(frame, str):
        return frame
    return "".join(_expand(part) for part in frame)


def record_frame(name: str, frame: Frame) -> dict[str, Any]:
    text = _text(frame)
    case: dict[str, Any] = {"name": name}
    if len(text) <= FRAME_INLINE_MAX:
        case["frame"] = text
    else:
        parts = _compress(frame) if isinstance(frame, str) else frame
        assert _text(parts) == text, f"{name}: the parts make another frame"
        case["frame_parts"] = [list(part) for part in parts]
    try:
        event = CLIENT_EVENT.validate_json(text)
    except ValidationError as error:
        message = str(error)
        if len(message) <= ERROR_INLINE_MAX:
            case["error"] = message
        else:
            case["error_bytes"] = len(message.encode("utf-8"))
            case["error_head"] = message[:ERROR_ENDS]
            case["error_tail"] = message[-ERROR_ENDS:]
    else:
        case["ok"] = event.model_dump(mode="json")
    return case


# ---------------------------------------------------------------- server events

BAD_EVENT_FRAME = '{"type": "input.text", "v": 2, "text": ""}'
"""The frame whose `bad_event` message is sent back in a server event below."""


def _bad_event_message() -> str:
    try:
        CLIENT_EVENT.validate_json(BAD_EVENT_FRAME)
    except ValidationError as error:
        return str(error)
    raise AssertionError("the frame is refused")


ESCAPES = 'héllo "q" \\ \n\t\r\b\f\x00\x1f\x7f\u2028\u2029 \U0001f600 </script> é\u0301'
"""Text that JSON writers escape differently: every control character, quotes, a backslash,
DEL, the line separators, an emoji, `</script>` and a combining accent."""

ERROR_CODES: list[ErrorCode] = [
    "bad_event",
    "not_started",
    "llm_failed",
    "stt_failed",
    "tts_failed",
    "no_speech",
    "audio_too_short",
    "speech_model_missing",
    "speech_engine_unavailable",
    "corrections_failed",
]


def server_events() -> list[tuple[str, Any]]:
    every_kind = [
        CorrectionItem(
            original="have went", suggestion="went", kind="grammar", explanation="Past simple."
        ),
        CorrectionItem(
            original="make a photo",
            suggestion="take a photo",
            kind="vocabulary",
            explanation="Se dice «take a photo».",
        ),
        CorrectionItem(
            original="recieve", suggestion="receive", kind="spelling", explanation="i before e."
        ),
        CorrectionItem(
            original="I am agree",
            suggestion="I agree",
            kind="naturalness",
            explanation="“Agree” is a verb: 你同意.",
        ),
    ]
    return [
        (
            "session.ready",
            SessionReady(level="B1", provider="Ollama Cloud", model="llama3.2:3b"),
        ),
        (
            "session.ready at A1 with a non-ASCII provider",
            SessionReady(level="A1", provider="Mi proveedor (España)", model="qwen3:0.6b"),
        ),
        (
            "session.ready at C2 (the ws api test)",
            SessionReady(level="C2", provider="Grader at Home", model="big"),
        ),
        (
            "transcript.final of a typed turn",
            TranscriptFinal(turn_id="t1", text="I goed home.", source="text"),
        ),
        (
            "transcript.final of a spoken turn that was cut",
            TranscriptFinal(turn_id="t2", text="I have went", source="voice", stt_ms=850, cut=True),
        ),
        (
            "transcript.final of a spoken turn without its time",
            TranscriptFinal(turn_id="t3", text="Hello", source="voice", stt_ms=None),
        ),
        (
            "transcript.final of zero milliseconds",
            TranscriptFinal(turn_id="t4", text="Hi", source="voice", stt_ms=0),
        ),
        (
            "transcript.final with text to escape",
            TranscriptFinal(turn_id="t5", text=ESCAPES, source="text"),
        ),
        ("assistant.text.delta", AssistantTextDelta(turn_id="t1", text="Hello")),
        ("assistant.text.delta of a space", AssistantTextDelta(turn_id="t1", text=" ")),
        (
            "assistant.text.delta with non-ASCII",
            AssistantTextDelta(turn_id="t1", text="¿Qué tal? 你好 \U0001f600"),
        ),
        ("assistant.text.done", AssistantTextDone(turn_id="t1", text="Hello there.")),
        (
            "assistant.text.done interrupted",
            AssistantTextDone(turn_id="t1", text="Hello th", interrupted=True),
        ),
        (
            "assistant.text.done empty and interrupted",
            AssistantTextDone(turn_id="t1", text="", interrupted=True),
        ),
        (
            "assistant.text.done with text to escape",
            AssistantTextDone(turn_id='t"1"', text=ESCAPES),
        ),
        (
            "assistant.audio.started",
            AssistantAudioStarted(turn_id="t1", sample_rate=24000),
        ),
        (
            "assistant.audio.started at 22050 Hz",
            AssistantAudioStarted(turn_id="t2", sample_rate=22050),
        ),
        ("assistant.audio.done", AssistantAudioDone(turn_id="t1")),
        (
            "assistant.audio.done interrupted",
            AssistantAudioDone(turn_id="t1", interrupted=True),
        ),
        (
            "correction with nothing to fix",
            Correction(turn_id="t1", corrected="I went home.", items=[], latency_ms=0),
        ),
        (
            "correction (the Python test)",
            Correction(turn_id="t1", corrected="I went home", items=every_kind[:1], latency_ms=900),
        ),
        (
            "correction of every kind",
            Correction(
                turn_id="t7",
                corrected="I agree: I took a photo and will receive it.",
                items=every_kind,
                latency_ms=1234,
            ),
        ),
        (
            "turn.metrics of an empty reply",
            TurnMetrics(turn_id="t1", first_token_ms=None, reply_ms=0),
        ),
        (
            "turn.metrics of a spoken reply",
            TurnMetrics(turn_id="t2", first_token_ms=320, reply_ms=2100, first_audio_ms=640),
        ),
        (
            "turn.metrics at the integer limits",
            TurnMetrics(
                turn_id="t3",
                first_token_ms=-9223372036854775808,
                reply_ms=9223372036854775807,
                first_audio_ms=0,
            ),
        ),
        *[
            (
                f"error {code}",
                ErrorEvent(
                    code=code,
                    message=f"Message for {code}.",
                    retryable=code not in ("bad_event", "not_started"),
                ),
            )
            for code in ERROR_CODES
        ],
        (
            "error bad_event with pydantic's message",
            ErrorEvent(code="bad_event", message=_bad_event_message(), retryable=False),
        ),
        (
            "error with a message to escape",
            ErrorEvent(code="llm_failed", message=ESCAPES, retryable=True),
        ),
    ]


def record_server_event(name: str, event: Any) -> dict[str, Any]:
    text = event.model_dump_json()
    assert SERVER_EVENT.validate_json(text) == event, f"{name}: does not read back"
    return {"name": name, "json": text}


# ---------------------------------------------------------------- how Python prints


def _ranges(points: list[int]) -> list[list[int]]:
    ranges: list[list[int]] = []
    for point in points:
        if ranges and ranges[-1][1] == point - 1:
            ranges[-1][1] = point
        else:
            ranges.append([point, point])
    return ranges


def _noncharacter(point: int) -> bool:
    return 0xFDD0 <= point <= 0xFDEF or point & 0xFFFE == 0xFFFE


def python_printing() -> dict[str, Any]:
    everything = range(sys.maxunicode + 1)
    unassigned = [
        point
        for point in everything
        if unicodedata.category(chr(point)) == "Cn" and not _noncharacter(point)
    ]
    skipped = set(unassigned)
    non_printable = [
        point for point in everything if point not in skipped and not chr(point).isprintable()
    ]
    return {
        "unicode": unicodedata.unidata_version,
        "non_printable": _ranges(non_printable),
        "unassigned": _ranges(unassigned),
        "floats": [repr(value) for value in _floats()],
    }


def _floats() -> list[float]:
    """Specials, the edges of `repr`'s two notations, powers of ten, integers around 2^53, and
    floats from a fixed sequence of bit patterns."""
    values = [0.0, -0.0, float("inf"), float("-inf"), float("nan"), 5e-324, -5e-324]
    values += [1e-4, 9.999999999999999e-5, 0.00010000000000000002, 1e16, 9999999999999998.0]
    values += [1.7976931348623157e308, 2.2250738585072014e-308, 2.225073858507201e-308]
    values += [10.0**exponent for exponent in range(-323, 309)]
    values += [-(10.0**exponent) for exponent in range(-20, 21)]
    values += [float(2**53 + offset) for offset in range(-3, 4)]
    values += [0.1, 0.2, 0.30000000000000004, 1 / 3, 2 / 3, 123456789.123456789, 4.35e-5]
    state = 0x2545F4914F6CDD1D
    while len(values) < 3000:
        state = (state * 6364136223846793005 + 1442695040888963407) % 2**64
        (value,) = struct.unpack("<d", struct.pack("<Q", state))
        if value == value and abs(value) != float("inf"):
            values.append(value)
    return values


# ---------------------------------------------------------------- main


def _compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, allow_nan=False)


def _is_case(value: Any) -> bool:
    return isinstance(value, dict) and "name" in value


def _layout(value: Any, depth: int = 0) -> str:
    """The golden as JSON: objects spread over lines, but each case, and each list of numbers,
    on one line of its own."""
    pad = "  " * depth
    if isinstance(value, dict) and value and not _is_case(value):
        members = [
            f"{pad}  {_compact(key)}: {_layout(item, depth + 1)}" for key, item in value.items()
        ]
        return "{\n" + ",\n".join(members) + f"\n{pad}}}"
    if isinstance(value, list) and value and all(_is_case(item) for item in value):
        cases = [f"{pad}  {_compact(item)}" for item in value]
        return "[\n" + ",\n".join(cases) + f"\n{pad}]"
    return _compact(value)


def _unique(names: list[str], where: str) -> None:
    duplicates = sorted({name for name in names if names.count(name) > 1})
    assert not duplicates, f"{where}: duplicate case names {duplicates}"


def main() -> None:
    speech: dict[str, list[dict[str, Any]]] = {}
    for body, (model, cases) in SPEECH_BODIES.items():
        _unique([name for name, _ in cases], body)
        speech[body] = [record_body(model, name, value) for name, value in cases]

    client: dict[str, list[dict[str, Any]]] = {}
    for section, frames in CLIENT_SECTIONS.items():
        _unique([name for name, _ in frames], section)
        client[section] = [record_frame(name, frame) for name, frame in frames]

    events = server_events()
    _unique([name for name, _ in events], "server_events")
    server = [record_server_event(name, event) for name, event in events]

    golden = {
        "speech": speech,
        "client_events": client,
        "server_events": server,
        "python": python_printing(),
    }
    OUTPUT.write_text(
        _layout(golden) + "\n",
        encoding="utf-8",
    )
    for body, cases_out in speech.items():
        refused = sum("errors" in case for case in cases_out)
        print(f"{body}: {len(cases_out)} cases ({len(cases_out) - refused} ok, {refused} refused)")
    for section, cases_out in client.items():
        accepted = sum("ok" in case for case in cases_out)
        print(
            f"client_events.{section}: {len(cases_out)} cases "
            f"({accepted} ok, {len(cases_out) - accepted} refused)"
        )
    print(f"server_events: {len(server)} events")


if __name__ == "__main__":
    main()
