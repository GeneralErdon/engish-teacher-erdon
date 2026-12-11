"""Record `speech_adapters.json`: what the Python api's speech adapters (`vt_api.adapters`: the
official `openai` SDK for speech-to-text, text-to-speech and the model lists, `httpx2` for
Speaches, whisper.cpp and the llama.cpp router) put on the wire and make of what comes back, for
the Rust speech adapter tests (`services/api/tests/speech_*.rs`, `speaches.rs`, `whispercpp.rs`
and `llama_router.rs`).

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_speech_adapters.py

A local HTTP server serves canned answers and captures every request. Each adapter talks to it on
the clients production gave it (`container.py`): `openai.AsyncOpenAI` over
`DefaultAsyncHttpxClient` with `max_retries=0` for speech-to-text and text-to-speech, a plain
`httpx2.AsyncClient` for the others; here without a proxy, and with a shorter timeout where a
scenario is about timing out. The variables the SDK reads (`OPENAI_*`) are removed first.

The sections:
- `versions`: the packages recorded.
- `bearer`: the llama.cpp router's per-launch key the local-mode scenarios send. Structured, not
  random, so secret scanners have nothing to flag; it is no credential.
- `scenarios`: each one builds one adapter and runs `calls` in order:
  - the setup: `adapter` (`stt`, `tts`, `speaches`, `whispercpp` or `router`); `base`, the path
    of its base URL on the server; `refused`, when nothing listens at the base URL;
    `client_timeout_s`, the client's timeout; for `tts`, `local` (the router's key, as local mode
    wires it, rather than `none`), `extra_body`, `speed_factor` and `aliases`; for `whispercpp`,
    `models_root`; for `router`, `aliases` (`null`: the adapter's default); and the module
    constants a scenario shortened to record a timeout (`patched`, e.g. `HEALTH_TIMEOUT_S`);
  - `calls`: `op` and its arguments: `transcribe` (`wav` as bytes, `model`, `timeout_s`),
    `synthesize` (`text`, `voice`: `model`, `voice`, `speed`, `sample_rate_hz`), `status`
    (`model`), `installed`, `voices` (`model`), `unload` (`model`), `load` (`model`),
    `is_speaches` and `running`;
  - `answers`: what the server answers, in turn, the last one repeated: `status`, `headers` and
    `body` (text) or `body_bytes`; `delay_s` then `then`; `close` (the connection closes after
    the request, with no answer); `truncated` (a head that declares `declared` bytes, then only
    `body`, then the connection closes); `chunked` (a 200 `audio/pcm` answer sent in these
    chunks, `gap_s` apart); `drop_after` (a chunked 200 that sends these bytes, then closes the
    connection); `stall_after` (one that sends these bytes, then nothing for `seconds`);
  - `requests`: every request that reached the server, in order: `method`, `path`, `query`,
    `headers` and `body`. The headers leave out the transport's (`host`, `content-length`,
    `accept-encoding`, `connection`, `transfer-encoding`), the user agent and the SDK's own
    `x-stainless-*`, none of which the Rust api sends. A multipart `content-type` has its random
    boundary written `{boundary}`. `body` is `null` for none, `{"json": ...}` for JSON,
    `{"multipart": [parts]}` for a form, each part with `name`, `filename`, `content_type`
    (`null` when absent), `headers` (the part's header names, lower case, in order) and `content`
    (text) or `content_bytes`;
  - `outcomes`, one per call: `text` (transcribe), `audio` (synthesize: every byte streamed, in
    one list, then `error`), `status` (a `ModelStatus`), `models` (installed: the strings,
    sorted, with `not_strings`, the `repr` of the other ids Python's set held, when there are
    any), `voices`, `value` (is_speaches, running) or `done` (unload, load); `error`, the
    `ProviderError` raised (`reason`, `message`, and `unreachable`: whether it was whisper.cpp's
    `EngineUnreachable`);
    or `escaped`, the type of another exception that left the adapter. `{base}` in a message or a
    status stands for the server's address, `http://127.0.0.1:<port>`.
"""

import asyncio
import json
import os
import socket
import threading
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.metadata import version
from pathlib import Path
from typing import Any

import httpx2
import openai

from vt_api.adapters import whispercpp
from vt_api.adapters.llama_router import LlamaRouter
from vt_api.adapters.openai_stt import OpenAISpeechToText
from vt_api.adapters.openai_tts import OpenAITextToSpeech
from vt_api.adapters.speaches import SpeachesServer
from vt_api.adapters.whispercpp import WhisperCppSpeechToText
from vt_api.domain.llm import ProviderError
from vt_api.domain.speech import (
    KOKORO_ALIAS,
    LOCAL_VOICE,
    LOCAL_VOICE_SPEED_FACTOR,
    EngineUnreachable,
    VoiceChoice,
)

OUTPUT = Path(__file__).with_name("speech_adapters.json")

BEARER = "router" * 3 + "2468"
"""The router's per-launch key, built: secret scanners flag key-like literals."""
WHISPER = "Systran/faster-distil-whisper-small.en"
KOKORO = "speaches-ai/Kokoro-82M-v1.0-ONNX"
PIPER = "speaches-ai/piper-en_US-lessac-medium"
LOCAL_KOKORO = LOCAL_VOICE.model_id
MODEL_A = "models--g--w/snapshots/r/a.bin"
MODEL_B = "models--g--w/snapshots/r/b.bin"
GEMMA = "gemma-3-4b-it"
WAV = b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x01\x00\xff\xfe\r\n--\r\nend"
"""Not UTF-8, with a line break and dashes, as a form's boundary has."""
SHORT = 0.3
"""The timeout of the scenarios that time out; their answers come a second late."""

_LEFT_OUT_HEADERS = {
    "host",
    "content-length",
    "accept-encoding",
    "connection",
    "transfer-encoding",
    "user-agent",
}

# ---------------------------------------------------------------- answers


@dataclass(frozen=True, slots=True)
class Respond:
    status: int
    body: bytes = b""
    headers: Mapping[str, str] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class Delay:
    seconds: float
    then: Respond


@dataclass(frozen=True, slots=True)
class Close:
    pass


@dataclass(frozen=True, slots=True)
class Truncated:
    status: int
    body: bytes
    declared: int
    headers: Mapping[str, str] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class Chunked:
    chunks: tuple[bytes, ...]
    gap_s: float = 0.05


@dataclass(frozen=True, slots=True)
class DropAfter:
    first: bytes


@dataclass(frozen=True, slots=True)
class StallAfter:
    first: bytes
    seconds: float


type Answer = Respond | Delay | Close | Truncated | Chunked | DropAfter | StallAfter


def _bytes_json(prefix: str, data: bytes) -> dict[str, Any]:
    """`{prefix: text}` for UTF-8, else `{prefix_bytes: [...]}`."""
    try:
        return {prefix: data.decode()}
    except UnicodeDecodeError:
        return {f"{prefix}_bytes": list(data)}


def to_json(answer: Answer) -> dict[str, Any]:
    match answer:
        case Respond(status, body, headers):
            return {"status": status, "headers": dict(headers), **_bytes_json("body", body)}
        case Delay(seconds, then):
            return {"delay_s": seconds, "then": to_json(then)}
        case Close():
            return {"close": True}
        case Truncated(status, body, declared, headers):
            return {
                "truncated": {
                    "status": status,
                    "headers": dict(headers),
                    "body": body.decode(),
                    "declared": declared,
                }
            }
        case Chunked(chunks, gap_s):
            return {"chunked": [list(chunk) for chunk in chunks], "gap_s": gap_s}
        case DropAfter(first):
            return {"drop_after": list(first)}
        case StallAfter(first, seconds):
            return {"stall_after": list(first), "seconds": seconds}


def as_json(status: int, body: object) -> Respond:
    return Respond(status, json.dumps(body).encode(), {"content-type": "application/json"})


def text(status: int, body: str) -> Respond:
    return Respond(status, body.encode(), {"content-type": "text/plain"})


def pcm(data: bytes) -> Respond:
    return Respond(200, data, {"content-type": "audio/pcm"})


def openai_models(*ids: str) -> Respond:
    data = [{"id": i, "object": "model", "created": 0, "owned_by": "speaches"} for i in ids]
    return as_json(200, {"object": "list", "data": data})


def llama_error(status: int, message: str, kind: str) -> Respond:
    """An error as llama.cpp's server writes it."""
    return as_json(status, {"error": {"code": status, "message": message, "type": kind}})


LOADED = text(200, "Load was successful!")
HEARD = as_json(200, {"text": " Hello there.\n"})


def heard(said: object) -> Respond:
    return as_json(200, {"text": said})


# ---------------------------------------------------------------- calls and scenarios


@dataclass(frozen=True, slots=True)
class Voice:
    model: str
    voice: str
    speed: float
    sample_rate_hz: int | None = None


KOKORO_VOICE = Voice(KOKORO, "af_heart", 0.95)
PIPER_VOICE = Voice(PIPER, "lessac", 1.0, 24000)


@dataclass(frozen=True, slots=True)
class Call:
    op: str
    model: str | None = None
    wav: bytes = WAV
    timeout_s: float = 30.0
    text: str = "Nice!"
    voice: Voice = KOKORO_VOICE

    def to_json(self) -> dict[str, Any]:
        match self.op:
            case "transcribe":
                return {
                    "op": self.op,
                    "wav": list(self.wav),
                    "model": self.model,
                    "timeout_s": self.timeout_s,
                }
            case "synthesize":
                voice = self.voice
                return {
                    "op": self.op,
                    "text": self.text,
                    "voice": {
                        "model": voice.model,
                        "voice": voice.voice,
                        "speed": voice.speed,
                        "sample_rate_hz": voice.sample_rate_hz,
                    },
                }
            case "installed" | "is_speaches" | "running":
                return {"op": self.op}
            case _:
                return {"op": self.op, "model": self.model}


def transcribe(model: str = WHISPER, timeout_s: float = 30.0, wav: bytes = WAV) -> Call:
    return Call("transcribe", model, wav=wav, timeout_s=timeout_s)


def synthesize(voice: Voice = KOKORO_VOICE, said: str = "Nice!") -> Call:
    return Call("synthesize", text=said, voice=voice)


def status(model: str) -> Call:
    return Call("status", model)


def voices(model: str) -> Call:
    return Call("voices", model)


def unload(model: str) -> Call:
    return Call("unload", model)


def load(model: str) -> Call:
    return Call("load", model)


INSTALLED = Call("installed")
IS_SPEACHES = Call("is_speaches")
RUNNING = Call("running")


@dataclass(frozen=True, slots=True)
class Scenario:
    adapter: str
    calls: Sequence[Call]
    answers: Sequence[Answer] = (Respond(500),)
    base: str = "/v1"
    refused: bool = False
    client_timeout_s: float = 30.0
    local: bool = False
    extra_body: Mapping[str, Any] | None = None
    speed_factor: float = 1.0
    aliases: Mapping[str, str] | None = None
    models_root: str = "/models"
    patched: Mapping[str, float] = field(default_factory=dict)

    def setup(self) -> dict[str, Any]:
        setup: dict[str, Any] = {
            "adapter": self.adapter,
            "base": self.base,
            "refused": self.refused,
            "client_timeout_s": self.client_timeout_s,
        }
        if self.adapter == "tts":
            setup |= {
                "local": self.local,
                "extra_body": dict(self.extra_body or {}),
                "speed_factor": self.speed_factor,
                "aliases": dict(self.aliases or {}),
            }
        if self.adapter == "router":
            setup["aliases"] = None if self.aliases is None else dict(self.aliases)
        if self.adapter == "whispercpp":
            setup["models_root"] = self.models_root
        if self.patched:
            setup["patched"] = dict(self.patched)
        return setup


def stt(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    return Scenario("stt", calls, answers, **setup)


def tts(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    return Scenario("tts", calls, answers, **setup)


def local_tts(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    """As local mode wires it: the router's key, streamed audio, the scaled speed, the alias."""
    return Scenario(
        "tts",
        calls,
        answers,
        local=True,
        extra_body={"stream_format": "audio"},
        speed_factor=LOCAL_VOICE_SPEED_FACTOR,
        aliases={LOCAL_KOKORO: KOKORO_ALIAS},
        **setup,
    )


def speaches(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    return Scenario("speaches", calls, answers, **setup)


def whisper(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    return Scenario("whispercpp", calls, answers, **setup)


def router(calls: Sequence[Call], answers: Sequence[Answer], **setup: Any) -> Scenario:
    return Scenario("router", calls, answers, base="", **setup)


REGISTRY = {
    "data": [
        {
            "id": KOKORO,
            "voices": [
                {"name": "af_heart", "language": "en-us", "gender": "female", "id": "af_heart"},
                {"name": "bm_george", "language": "en-gb", "gender": "male", "id": "bm_george"},
                {"name": "jf_alpha", "language": "ja", "gender": "female", "id": "jf_alpha"},
            ],
        },
        {"id": PIPER, "voices": [{"name": "lessac", "id": "lessac"}]},
    ]
}
ODD_VOICES = {
    "data": [
        {
            "id": "odd/voices",
            "voices": [
                {"id": "upper", "language": "EN-GB", "gender": "Female"},
                {"id": "bare-en", "language": "en", "gender": "male"},
                {"id": "australian", "name": "Aussie", "language": "en-au", "gender": ""},
                {"id": "null-language", "language": None, "gender": None},
                {"id": "english-word", "language": "english", "gender": "female"},
                {"id": "french", "language": "fr-fr", "gender": "female"},
                {"id": "en-prefix", "language": "En-Us", "gender": "male"},
            ],
        },
        {"id": "no/voices"},
        {"id": "empty/voices", "voices": []},
    ]
}
ROUTER_VOICES = [
    "af_heart",
    "am_adam",
    "bf_emma",
    "bm_george",
    "ef_dora",
    "jf_alpha",
    "zm_yunjian",
    "af",
    "af_",
    "Af_upper",
    "ax_unknown",
    "cf_other",
    "a_f",
    "",
    7,
    None,
    ["af_list"],
]
"""Kokoro's names in the router's order, then names that are not English voices, and entries that
are not names at all."""


def props(names: object) -> Respond:
    return as_json(
        200,
        {
            "default_generation_settings": {"params": {"temperature": 0.8}, "n_ctx": 4096},
            "model_alias": KOKORO_ALIAS,
            "voices": names,
        },
    )


SCENARIOS: dict[str, Scenario] = {
    # ------------------------------------------------ speech-to-text (OpenAI-compatible)
    "stt_transcribes": stt([transcribe()], [as_json(200, {"text": " I went home. "})]),
    "stt_strips_as_python_does": stt(
        [transcribe()], [as_json(200, {"text": "\x1f\u3000 I went home.\x1c\x85 "})]
    ),
    "stt_base_with_trailing_slash": stt(
        [transcribe()], [as_json(200, {"text": "Hi."})], base="/v1/"
    ),
    "stt_base_without_path": stt(
        [transcribe(), transcribe()], [as_json(200, {"text": "Hi."}), Close()], base=""
    ),
    "stt_text_null": stt([transcribe()], [as_json(200, {"text": None})]),
    "stt_no_text": stt([transcribe()], [as_json(200, {"words": []})]),
    "stt_not_json": stt([transcribe()], [text(200, "I went home.")]),
    "stt_400_json": stt([transcribe()], [as_json(400, {"detail": "Invalid file format"})]),
    "stt_401": stt([transcribe()], [as_json(401, {"detail": "no"})]),
    "stt_404": stt([transcribe()], [as_json(404, {"detail": "Model not found"})]),
    "stt_429": stt([transcribe()], [text(429, "slow down")]),
    "stt_500_text": stt([transcribe()], [text(500, "  boom  ")]),
    "stt_500_empty": stt([transcribe()], [Respond(500)]),
    "stt_503_json": stt([transcribe()], [as_json(503, {"error": {"message": "busy"}})]),
    "stt_closed": stt([transcribe()], [Close()]),
    "stt_truncated": stt(
        [transcribe()],
        [Truncated(200, b'{"text": "I we', 40, {"content-type": "application/json"})],
    ),
    "stt_refused": stt([transcribe()], [], refused=True),
    "stt_times_out": stt(
        [transcribe(timeout_s=SHORT)], [Delay(1.0, as_json(200, {"text": "late"}))]
    ),
    "stt_status_ready": stt([status(WHISPER)], [openai_models("other", WHISPER)]),
    "stt_status_not_downloaded": stt([status(WHISPER)], [openai_models("other")]),
    "stt_status_empty_list": stt([status(WHISPER)], [as_json(200, {"object": "list", "data": []})]),
    "stt_status_500": stt([status(WHISPER)], [text(500, "boom")]),
    "stt_status_401": stt([status(WHISPER)], [as_json(401, {"error": "bad key"})]),
    "stt_status_refused": stt([status(WHISPER)], [], refused=True),
    "stt_status_times_out": stt(
        [status(WHISPER)], [Delay(1.0, openai_models(WHISPER))], client_timeout_s=SHORT
    ),
    "stt_status_base_without_path": stt([status(WHISPER)], [openai_models(WHISPER)], base=""),
    "stt_status_not_json": stt([status(WHISPER)], [text(200, "<html>hi</html>")]),
    "stt_status_without_data": stt([status(WHISPER)], [as_json(200, {"models": [WHISPER]})]),
    "stt_json_as_plain_text": stt(
        [transcribe()],
        [Respond(200, b'{"text": " I went home. "}', {"content-type": "text/plain"})],
    ),
    "stt_status_json_as_plain_text": stt(
        [status(WHISPER)],
        [
            Respond(
                200,
                json.dumps({"data": [{"id": WHISPER}]}).encode(),
                {"content-type": "text/plain"},
            )
        ],
    ),
    "stt_status_data_an_object": stt(
        [status(WHISPER)], [as_json(200, {"object": "list", "data": {"id": WHISPER}})]
    ),
    "stt_status_items_not_objects": stt(
        [status(WHISPER)], [as_json(200, {"object": "list", "data": [WHISPER, 5, None]})]
    ),
    "stt_status_item_without_id": stt(
        [status(WHISPER)], [as_json(200, {"object": "list", "data": [{"name": WHISPER}]})]
    ),
    # ------------------------------------------------ text-to-speech (OpenAI-compatible)
    "tts_kokoro": tts([synthesize()], [pcm(b"\x01\x00\x02\x00\x03\x00")]),
    "tts_chunked": tts([synthesize()], [Chunked((b"\x01\x00\x02\x00", b"\x03", b"\x00\x04\x00"))]),
    "tts_odd_length_drops_the_last_byte": tts([synthesize()], [pcm(b"\x01\x00\x02")]),
    "tts_empty_audio": tts([synthesize()], [pcm(b"")]),
    "tts_piper_asks_for_24k": tts([synthesize(PIPER_VOICE), synthesize()], [pcm(b"\x01\x00")]),
    "tts_zero_rate_is_not_sent": tts(
        [synthesize(Voice(PIPER, "lessac", 1.0, 0))], [pcm(b"\x01\x00")]
    ),
    "tts_speeds": tts(
        [
            synthesize(Voice(KOKORO, "af_heart", 1.5)),
            synthesize(Voice(KOKORO, "af_heart", 0.1 + 0.2)),
            synthesize(Voice(KOKORO, "af_heart", 1.0), said='Two\nlines é "quoted"'),
        ],
        [pcm(b"\x01\x00")],
    ),
    "tts_base_without_path": tts([synthesize()], [pcm(b"\x01\x00")], base=""),
    "tts_404": tts([synthesize()], [as_json(404, {"detail": "Model not found"})]),
    "tts_400_json": tts([synthesize()], [as_json(400, {"detail": "Unknown voice"})]),
    "tts_401": tts([synthesize()], [text(401, "who are you")]),
    "tts_500_text": tts([synthesize()], [text(500, "boom")]),
    "tts_500_empty": tts([synthesize()], [Respond(500)]),
    "tts_refused": tts([synthesize()], [], refused=True),
    "tts_closed": tts([synthesize()], [Close()]),
    "tts_times_out": tts([synthesize()], [Delay(1.0, pcm(b"\x01\x00"))], client_timeout_s=SHORT),
    "tts_dropped_after_first_chunk": tts([synthesize()], [DropAfter(b"\x01\x00\x02\x00")]),
    "tts_stalls_after_first_chunk": tts(
        [synthesize()], [StallAfter(b"\x01\x00\x02\x00", 1.0)], client_timeout_s=SHORT
    ),
    "tts_status_ready": tts([status(KOKORO)], [openai_models(KOKORO)]),
    "tts_status_not_downloaded": tts([status(KOKORO)], [openai_models(PIPER)]),
    "tts_status_404": tts([status(KOKORO)], [as_json(404, {"detail": "Not Found"})]),
    "tts_status_refused": tts([status(KOKORO)], [], refused=True),
    "tts_local_kokoro": local_tts(
        [synthesize(Voice(LOCAL_KOKORO, "af_heart", 0.95))], [pcm(b"\x01\x00\x02\x00")]
    ),
    "tts_local_piper_and_kokoro": local_tts(
        [
            synthesize(PIPER_VOICE),
            synthesize(Voice(LOCAL_KOKORO, "af_heart", 1.0)),
            synthesize(PIPER_VOICE),
        ],
        [pcm(b"\x01\x00")],
    ),
    "tts_local_status_uses_the_alias": local_tts(
        [status(LOCAL_KOKORO), status(KOKORO)],
        [
            as_json(
                200,
                {
                    "object": "list",
                    "data": [
                        {"id": KOKORO_ALIAS, "object": "model", "created": 0, "owned_by": "x"},
                        {"id": GEMMA, "object": "model", "created": 0, "owned_by": "x"},
                    ],
                },
            )
        ],
    ),
    "tts_local_error_echoes_the_key": local_tts(
        [synthesize(Voice(LOCAL_KOKORO, "af_heart", 1.0))],
        [llama_error(400, f"bad request with key {BEARER}", "invalid_request_error")],
    ),
    "tts_local_status_echoes_the_key": local_tts(
        [status(LOCAL_KOKORO)],
        [llama_error(400, f"bad request with key {BEARER}", "invalid_request_error")],
    ),
    "tts_local_401": local_tts(
        [synthesize(Voice(LOCAL_KOKORO, "af_heart", 1.0))],
        [llama_error(401, "Invalid API Key", "authentication_error")],
    ),
    "tts_extra_body_overrides_the_body": tts(
        [synthesize(PIPER_VOICE), synthesize()],
        [pcm(b"\x01\x00")],
        extra_body={"response_format": "wav", "sample_rate": 16000, "stream_format": "audio"},
    ),
    "tts_unaliased_model_is_sent_as_it_is": tts(
        [synthesize(Voice(LOCAL_KOKORO, "af_heart", 0.95))], [pcm(b"\x01\x00")]
    ),
    # ------------------------------------------------ Speaches
    "speaches_installed": speaches(
        [INSTALLED], [as_json(200, {"data": [{"id": "a/one", "task": "x"}, {"id": "b/two"}]})]
    ),
    "speaches_installed_trailing_slash": speaches(
        [INSTALLED], [as_json(200, {"data": []})], base="/v1/"
    ),
    "speaches_installed_without_v1": speaches([INSTALLED], [as_json(200, {"data": []})], base=""),
    "speaches_installed_under_a_prefix": speaches(
        [INSTALLED, unload(KOKORO), IS_SPEACHES],
        [as_json(200, {"data": []}), Respond(200), as_json(200, REGISTRY)],
        base="/speaches/v1",
    ),
    "speaches_installed_v1_not_at_the_end": speaches(
        [INSTALLED], [as_json(200, {"data": []})], base="/v1/speaches"
    ),
    "speaches_refused": speaches([INSTALLED], [], refused=True),
    "speaches_times_out": speaches(
        [INSTALLED], [Delay(1.0, as_json(200, {"data": []}))], client_timeout_s=SHORT
    ),
    "speaches_closed": speaches([INSTALLED], [Close()]),
    "speaches_503": speaches([INSTALLED], [text(503, "busy")]),
    "speaches_500_json": speaches([INSTALLED], [as_json(500, {"detail": "it broke"})]),
    "speaches_404": speaches([INSTALLED], [Respond(404)]),
    "speaches_401": speaches([INSTALLED], [text(401, "no")]),
    "speaches_400": speaches([INSTALLED], [text(400, "  bad\n")]),
    "speaches_not_json": speaches([INSTALLED], [text(200, "<html>hi</html>")]),
    "speaches_empty_body": speaches([INSTALLED], [Respond(200)]),
    "speaches_no_data": speaches([INSTALLED], [as_json(200, {"hello": 1})]),
    "speaches_data_not_a_list": speaches([INSTALLED], [as_json(200, {"data": "x"})]),
    "speaches_model_without_id": speaches([INSTALLED], [as_json(200, {"data": [{"name": "x"}]})]),
    "speaches_model_not_an_object": speaches([INSTALLED], [as_json(200, {"data": [1]})]),
    "speaches_list_not_an_object": speaches([INSTALLED], [as_json(200, [1, 2])]),
    "speaches_voices": speaches(
        [voices(KOKORO), voices(PIPER), voices("nobody/home")], [as_json(200, REGISTRY)]
    ),
    "speaches_odd_voices": speaches(
        [voices("odd/voices"), voices("no/voices"), voices("empty/voices")],
        [as_json(200, ODD_VOICES)],
    ),
    "speaches_registry_failure_is_not_kept": speaches(
        [voices(KOKORO), voices(KOKORO), voices(PIPER)], [Respond(500), as_json(200, REGISTRY)]
    ),
    "speaches_registry_shape": speaches([voices(KOKORO)], [as_json(200, [1, 2])]),
    "speaches_registry_without_data": speaches([voices(KOKORO)], [as_json(200, {"models": []})]),
    "speaches_registry_entry_without_id": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"voices": []}]})]
    ),
    "speaches_registry_entry_not_an_object": speaches(
        [voices(KOKORO)], [as_json(200, {"data": ["kokoro"]})]
    ),
    "speaches_installed_ids_not_strings": speaches(
        [INSTALLED],
        [
            as_json(
                200,
                {"data": [{"id": 5}, {"id": None}, {"id": True}, {"id": 1.5}, {"id": "a/one"}]},
            )
        ],
    ),
    "speaches_installed_id_a_list": speaches(
        [INSTALLED], [as_json(200, {"data": [{"id": ["a/one"]}]})]
    ),
    "speaches_installed_id_an_object": speaches(
        [INSTALLED], [as_json(200, {"data": [{"id": {"a": 1}}]})]
    ),
    "speaches_more_languages": speaches(
        [voices("more/languages")],
        [
            as_json(
                200,
                {
                    "data": [
                        {
                            "id": "more/languages",
                            "voices": [
                                {"id": "upper-us", "language": "EN-us"},
                                {"id": "underscore", "language": "en_US"},
                                {"id": "mixed-gb", "language": "En-Gb"},
                                {"id": "empty", "language": ""},
                                {"id": "eng", "language": "eng"},
                                {"id": "just-e", "language": "e"},
                                {"id": "space-first", "language": " en-us"},
                                {"id": "fullwidth", "language": "\uff25\uff2e"},
                                {"id": "dotted", "language": "EN-US\u0130"},
                            ],
                        }
                    ]
                },
            )
        ],
    ),
    "speaches_more_genders": speaches(
        [voices("more/genders")],
        [
            as_json(
                200,
                {
                    "data": [
                        {
                            "id": "more/genders",
                            "voices": [
                                {"id": "one", "gender": 1},
                                {"id": "true", "gender": True},
                                {"id": "zero", "gender": 0},
                                {"id": "empty-list", "gender": []},
                                {"id": "empty-object", "gender": {}},
                                {"id": "upper", "gender": "Male"},
                                {"id": "spaced", "gender": "female "},
                                {"id": "float", "gender": 1.5},
                            ],
                        }
                    ]
                },
            )
        ],
    ),
    "speaches_gender_a_list": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": KOKORO, "voices": [{"id": "x", "gender": ["female"]}]}]})],
    ),
    "speaches_gender_an_object": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": KOKORO, "voices": [{"id": "x", "gender": {"a": 1}}]}]})],
    ),
    "speaches_voice_id_not_a_string": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": [{"id": 5}]}]})]
    ),
    "speaches_voice_name_null": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": KOKORO, "voices": [{"id": "x", "name": None}]}]})],
    ),
    "speaches_voice_language_a_number": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": KOKORO, "voices": [{"id": "x", "language": 5}]}]})],
    ),
    "speaches_voices_empty_object": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": {}}]})]
    ),
    "speaches_voices_empty_string": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": ""}]})]
    ),
    "speaches_voices_an_object": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": KOKORO, "voices": {"af_heart": {"id": "af_heart"}}}]})],
    ),
    "speaches_voices_a_string": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": "af_heart"}]})]
    ),
    "speaches_entry_id_not_a_string": speaches(
        [voices(KOKORO)],
        [as_json(200, {"data": [{"id": 5, "voices": []}, {"id": KOKORO, "voices": []}]})],
    ),
    "speaches_voice_without_id": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": [{"name": "x"}]}]})]
    ),
    "speaches_voice_not_an_object": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": ["af_heart"]}]})]
    ),
    "speaches_voices_null": speaches(
        [voices(KOKORO)], [as_json(200, {"data": [{"id": KOKORO, "voices": None}]})]
    ),
    "speaches_malformed_entry_after_the_match": speaches(
        [IS_SPEACHES, voices(KOKORO), voices(PIPER)],
        [
            as_json(
                200,
                {
                    "data": [
                        {"id": KOKORO, "voices": [{"id": "af_heart", "language": "en-us"}]},
                        {"voices": []},
                        {"id": PIPER, "voices": []},
                    ]
                },
            )
        ],
    ),
    "speaches_is_speaches": speaches(
        [IS_SPEACHES, IS_SPEACHES, voices(KOKORO)], [as_json(200, REGISTRY)]
    ),
    "speaches_is_speaches_asks_again_after_a_failure": speaches(
        [IS_SPEACHES, IS_SPEACHES, IS_SPEACHES], [Respond(503), as_json(200, REGISTRY)]
    ),
    "speaches_is_speaches_other_server": speaches([IS_SPEACHES], [Respond(404)]),
    "speaches_is_speaches_other_json": speaches([IS_SPEACHES], [as_json(200, {"hello": 1})]),
    "speaches_is_speaches_not_json": speaches([IS_SPEACHES], [text(200, "<html>hi</html>")]),
    "speaches_is_speaches_refused": speaches([IS_SPEACHES], [], refused=True),
    "speaches_unload": speaches([unload(KOKORO)], [Respond(200)]),
    "speaches_unload_odd_id": speaches([unload("org/model name+v1")], [Respond(200)]),
    "speaches_unload_not_loaded": speaches([unload(KOKORO)], [as_json(404, {"detail": "no"})]),
    "speaches_unload_500": speaches([unload(KOKORO)], [text(500, "boom")]),
    "speaches_unload_refused": speaches([unload(KOKORO)], [], refused=True),
    "speaches_unload_query_and_fragment": speaches(
        [unload("org/model?x=1&y=2#frag"), unload("org/caf\u00e9 model"), unload("org/a#b?c")],
        [Respond(200)],
    ),
    # ------------------------------------------------ whisper.cpp
    "whispercpp_transcribes": whisper([transcribe(MODEL_A)], [LOADED, HEARD]),
    "whispercpp_load_then_transcribe": whisper(
        [load(MODEL_A), transcribe(MODEL_A), transcribe(MODEL_B), load(MODEL_B)],
        [LOADED, HEARD, LOADED, HEARD, LOADED],
    ),
    "whispercpp_models_root_slashes": whisper([load(MODEL_A)], [LOADED], models_root="/models//"),
    "whispercpp_models_root_dot": whisper([load(MODEL_A)], [LOADED], models_root="."),
    "whispercpp_models_root_slash_only": whisper([load(MODEL_A)], [LOADED], models_root="/"),
    "whispercpp_base_trailing_slash": whisper([load(MODEL_A)], [LOADED], base="/v1/"),
    "whispercpp_annotations": whisper(
        [load(MODEL_A)] + [transcribe(MODEL_A)] * 12,
        [
            LOADED,
            heard("[BLANK_AUDIO]"),
            heard(" [ Silence ]\n"),
            heard("(music) ♪"),
            heard(" [MUSIC] (applause) ♫ ♬♩\n"),
            heard("Hello [laughs]"),
            heard("♪ I like to sing ♪"),
            heard("[unclosed"),
            heard("[a [b] c]"),
            heard("[a]\x1f(b)\u3000\u2028"),
            heard("\x1fHello there.\x1c"),
            heard("(a)(b)"),
            heard("Tschüss [x]"),
        ],
    ),
    "whispercpp_annotations_more": whisper(
        [load(MODEL_A)] + [transcribe(MODEL_A)] * 10,
        [
            LOADED,
            heard("[a\nb]"),
            heard("[unclosed (music)"),
            heard("[unclosed (music) words"),
            heard("((a) b)"),
            heard("((a))"),
            heard("[a ( b ] c )"),
            heard("(a [b) c]"),
            heard("]["),
            heard(")("),
            heard("[]()"),
        ],
    ),
    "whispercpp_text_not_a_string_more": whisper(
        [load(MODEL_A)] + [transcribe(MODEL_A)] * 6,
        [
            LOADED,
            heard(True),
            heard(1.0),
            heard(1e22),
            heard(-0.0),
            heard(""),
            heard(" \t "),
        ],
    ),
    "whispercpp_text_not_a_string": whisper(
        [load(MODEL_A)] + [transcribe(MODEL_A)] * 4,
        [LOADED, heard(None), heard(5), heard(["a", 1.5]), heard({"t": True})],
    ),
    "whispercpp_bad_answers": whisper(
        [load(MODEL_A)] + [transcribe(MODEL_A)] * 5,
        [
            LOADED,
            text(200, "not json"),
            as_json(200, {"nope": 1}),
            as_json(200, ["text"]),
            Respond(200),
            HEARD,
        ],
    ),
    "whispercpp_load_errors_more": whisper(
        [load(MODEL_A)] * 4,
        [
            Respond(
                500, b'{"error": "first", "error": "last"}', {"content-type": "application/json"}
            ),
            as_json(500, {"error": 1.5}),
            as_json(500, {"error": ["a", None]}),
            as_json(500, "just a string"),
        ],
    ),
    "whispercpp_load_errors": whisper(
        [load(MODEL_A)] * 7,
        [
            as_json(400, {"error": "model not found!"}),
            text(500, "boom"),
            as_json(500, {"error": {"code": 1, "why": "x"}}),
            as_json(500, {"other": 1}),
            as_json(500, [1]),
            Respond(404),
            as_json(503, {"error": None}),
        ],
    ),
    "whispercpp_failed_load_is_forgotten": whisper(
        [load(MODEL_A), load(MODEL_B), transcribe(MODEL_A)],
        [LOADED, as_json(400, {"error": "model not found!"}), LOADED, HEARD],
    ),
    "whispercpp_failed_transcription_is_forgotten": whisper(
        [transcribe(MODEL_A), transcribe(MODEL_A)],
        [LOADED, as_json(500, {"error": "failed to process audio"}), LOADED, HEARD],
    ),
    "whispercpp_bad_answer_keeps_the_model": whisper(
        [transcribe(MODEL_A), transcribe(MODEL_A)], [LOADED, text(200, "not json"), HEARD]
    ),
    "whispercpp_dropped_once": whisper(
        [transcribe(MODEL_A), transcribe(MODEL_A)], [LOADED, Close(), HEARD, HEARD]
    ),
    "whispercpp_load_dropped_once": whisper(
        [load(MODEL_A), transcribe(MODEL_A)], [Close(), LOADED, HEARD]
    ),
    "whispercpp_truncated_once": whisper(
        [load(MODEL_A), transcribe(MODEL_A)],
        [
            LOADED,
            Truncated(200, b'{"text": "Hel', 40, {"content-type": "application/json"}),
            HEARD,
        ],
    ),
    "whispercpp_dropped_twice": whisper(
        [load(MODEL_A), transcribe(MODEL_A), load(MODEL_B)], [LOADED, Close()]
    ),
    "whispercpp_refused": whisper(
        [load(MODEL_A), transcribe(MODEL_A), status(MODEL_A), RUNNING], [], refused=True
    ),
    "whispercpp_times_out": whisper(
        [load(MODEL_A), transcribe(MODEL_A, timeout_s=SHORT), transcribe(MODEL_A)],
        [LOADED, Delay(1.0, HEARD), LOADED, HEARD],
    ),
    "whispercpp_dropped_then_times_out": whisper(
        [load(MODEL_A), transcribe(MODEL_A, timeout_s=SHORT)],
        [LOADED, Close(), Delay(1.0, HEARD)],
    ),
    "whispercpp_load_times_out": whisper(
        [load(MODEL_A)], [Delay(1.0, LOADED)], patched={"LOAD_TIMEOUT_S": SHORT}
    ),
    "whispercpp_health_cut_off": whisper(
        [RUNNING, RUNNING, status(MODEL_A)],
        [
            Truncated(200, b'{"status": "o', 40, {"content-type": "application/json"}),
            Truncated(503, b'{"status": "lo', 40, {"content-type": "application/json"}),
            Truncated(200, b'{"status": "o', 40, {"content-type": "application/json"}),
        ],
    ),
    "whispercpp_running": whisper(
        [RUNNING] * 5,
        [
            as_json(200, {"status": "ok"}),
            as_json(503, {"status": "loading model"}),
            Respond(404),
            Close(),
            text(500, "boom"),
        ],
    ),
    "whispercpp_running_times_out": whisper(
        [RUNNING],
        [Delay(1.0, as_json(200, {"status": "ok"}))],
        patched={"HEALTH_TIMEOUT_S": SHORT},
    ),
    "whispercpp_status": whisper(
        [status(MODEL_A)] * 5,
        [
            as_json(200, {"status": "ok"}),
            as_json(503, {"status": "loading model"}),
            Respond(404),
            text(500, " boom "),
            Close(),
        ],
    ),
    "whispercpp_status_times_out": whisper(
        [status(MODEL_A)],
        [Delay(1.0, as_json(200, {"status": "ok"}))],
        patched={"HEALTH_TIMEOUT_S": SHORT},
    ),
    # ------------------------------------------------ the llama.cpp router
    "router_voices": router([voices(LOCAL_KOKORO)], [props(ROUTER_VOICES)]),
    "router_voices_of_other_models": router(
        [voices(KOKORO), voices(GEMMA), voices(KOKORO_ALIAS)], [props(ROUTER_VOICES)]
    ),
    "router_voices_with_aliases": router(
        [voices("acme/Voice-GGUF"), voices(LOCAL_KOKORO)],
        [props(["af_heart"])],
        aliases={"acme/Voice-GGUF": KOKORO_ALIAS},
    ),
    "router_voices_none_listed": router([voices(LOCAL_KOKORO)], [as_json(200, {"model": "x"})]),
    "router_voices_a_string": router([voices(LOCAL_KOKORO)], [props("af_heart")]),
    "router_voices_not_json": router([voices(LOCAL_KOKORO)], [text(200, "<html>x</html>")]),
    "router_voices_a_list": router([voices(LOCAL_KOKORO)], [as_json(200, ["af_heart"])]),
    "router_voices_400": router(
        [voices(LOCAL_KOKORO)],
        [llama_error(400, "model 'kokoro' not found", "invalid_request_error")],
    ),
    "router_voices_400_not_running": router(
        [voices(LOCAL_KOKORO)],
        [llama_error(400, "model is not running", "invalid_request_error")],
    ),
    "router_voices_401": router(
        [voices(LOCAL_KOKORO)], [llama_error(401, "Invalid API Key", "authentication_error")]
    ),
    "router_voices_503": router(
        [voices(LOCAL_KOKORO)], [llama_error(503, "Loading model", "unavailable_error")]
    ),
    "router_voices_refused": router([voices(LOCAL_KOKORO)], [], refused=True),
    "router_voices_times_out": router(
        [voices(LOCAL_KOKORO)], [Delay(1.0, props([]))], client_timeout_s=SHORT
    ),
    "router_voices_closed": router([voices(LOCAL_KOKORO)], [Close()]),
    "router_voices_null": router([voices(LOCAL_KOKORO)], [props(None)]),
    "router_voices_a_number": router([voices(LOCAL_KOKORO)], [props(5)]),
    "router_voices_true": router([voices(LOCAL_KOKORO)], [props(True)]),
    "router_voices_an_object": router(
        [voices(LOCAL_KOKORO)], [props({"af_heart": 1, "jf_alpha": 2, "bm_george": None})]
    ),
    "router_voices_body_null": router([voices(LOCAL_KOKORO)], [as_json(200, None)]),
    "router_installed_asks_nothing": router([INSTALLED, IS_SPEACHES], []),
    "router_unload": router(
        [unload(LOCAL_KOKORO), unload(GEMMA)], [as_json(200, {"success": True})]
    ),
    "router_unload_not_running": router(
        [unload(LOCAL_KOKORO)],
        [llama_error(400, "model is not running", "invalid_request_error")],
    ),
    "router_unload_500": router([unload(LOCAL_KOKORO)], [llama_error(500, "boom", "server_error")]),
    "router_unload_refused": router([unload(LOCAL_KOKORO)], [], refused=True),
    "router_load": router([load(GEMMA)], [as_json(200, {"success": True})]),
    "router_load_already_running": router(
        [load(GEMMA)], [llama_error(400, "model is already running", "invalid_request_error")]
    ),
    "router_load_fine_inside_other_text": router(
        [load(GEMMA)], [text(400, "error: model is already running (instance 3)")]
    ),
    "router_load_fine_but_not_400": router(
        [load(GEMMA)], [llama_error(500, "model is already running", "server_error")]
    ),
    "router_load_404": router(
        [load(GEMMA)], [llama_error(404, "File Not Found", "not_found_error")]
    ),
    "router_load_401": router(
        [load(GEMMA)], [llama_error(401, "Invalid API Key", "authentication_error")]
    ),
    "router_load_failed_to_load": router(
        [load(GEMMA)],
        [llama_error(500, "model name=gemma-3-4b-it failed to load", "server_error")],
    ),
    "router_load_echoes_the_key": router(
        [load(GEMMA)],
        [llama_error(400, f"bad request with key {BEARER}", "invalid_request_error")],
    ),
    "router_load_refused": router([load(GEMMA)], [], refused=True),
    "router_load_times_out": router(
        [load(GEMMA)], [Delay(1.0, as_json(200, {"success": True}))], client_timeout_s=SHORT
    ),
}

# ---------------------------------------------------------------- the server


def _parse_multipart(content_type: str, raw: bytes) -> tuple[str, list[dict[str, Any]]]:
    """The boundary, and the form's parts."""
    boundary = content_type.split("boundary=", 1)[1].strip().strip('"')
    delimiter = b"--" + boundary.encode()
    sections = raw.split(delimiter)
    if sections[0] != b"" or sections[-1] != b"--\r\n":
        raise SystemExit(f"an unexpected form: {raw!r}")
    parts = []
    for section in sections[1:-1]:
        if not section.startswith(b"\r\n") or not section.endswith(b"\r\n"):
            raise SystemExit(f"an unexpected part: {section!r}")
        head, _, content = section[2:-2].partition(b"\r\n\r\n")
        names = []
        part: dict[str, Any] = {"name": None, "filename": None, "content_type": None}
        for line in head.decode().split("\r\n"):
            name, _, value = line.partition(":")
            names.append(name.strip().lower())
            value = value.strip()
            if name.strip().lower() == "content-disposition":
                for param in value.split(";")[1:]:
                    key, _, quoted = param.strip().partition("=")
                    part[key] = quoted.strip('"')
            elif name.strip().lower() == "content-type":
                part["content_type"] = value
        parts.append({**part, "headers": names, **_bytes_json("content", content)})
    return boundary, parts


class Server:
    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.answers: Sequence[Answer] = ()
        server = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self) -> None:
                self._serve()

            def do_POST(self) -> None:
                self._serve()

            def do_DELETE(self) -> None:
                self._serve()

            def log_message(self, format: str, *args: object) -> None:
                pass

            def _body(self) -> bytes:
                if self.headers.get("transfer-encoding", "").lower() == "chunked":
                    raw = b""
                    while (size := int(self.rfile.readline().strip(), 16)) > 0:
                        raw += self.rfile.read(size)
                        self.rfile.readline()
                    self.rfile.readline()
                    return raw
                length = int(self.headers.get("content-length") or 0)
                return self.rfile.read(length) if length else b""

            def _serve(self) -> None:
                raw = self._body()
                path, _, query = self.path.partition("?")
                headers = {
                    name.lower(): value
                    for name, value in self.headers.items()
                    if name.lower() not in _LEFT_OUT_HEADERS
                    and not name.lower().startswith("x-stainless-")
                }
                content_type = headers.get("content-type", "")
                body: dict[str, Any] | None = None
                if content_type.startswith("multipart/form-data"):
                    boundary, parts = _parse_multipart(content_type, raw)
                    headers["content-type"] = content_type.replace(boundary, "{boundary}")
                    body = {"multipart": parts}
                elif raw and content_type.startswith("application/json"):
                    body = {"json": json.loads(raw)}
                elif raw:
                    raise SystemExit(f"an unexpected body: {content_type} {raw!r}")
                server.requests.append(
                    {
                        "method": self.command,
                        "path": path,
                        "query": query,
                        "headers": dict(sorted(headers.items())),
                        "body": body,
                    }
                )
                answers = server.answers
                try:
                    self._answer(answers[min(len(server.requests), len(answers)) - 1])
                except BrokenPipeError, ConnectionResetError:
                    self.close_connection = True  # the client gave up waiting: a timeout

            def _head(self, status: int, headers: Mapping[str, str]) -> None:
                self.send_response(status)
                for name, value in headers.items():
                    self.send_header(name, value)

            def _stream_head(self) -> None:
                self._head(200, {"content-type": "audio/pcm", "transfer-encoding": "chunked"})
                self.end_headers()

            def _chunk(self, data: bytes) -> None:
                self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
                self.wfile.flush()

            def _close(self) -> None:
                self.wfile.flush()
                self.connection.shutdown(socket.SHUT_RDWR)
                self.close_connection = True

            def _answer(self, answer: Answer) -> None:
                match answer:
                    case Respond(status, body, headers):
                        self._head(status, headers)
                        self.send_header("content-length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                    case Delay(seconds, then):
                        time.sleep(seconds)
                        self._answer(then)
                    case Close():
                        self._close()
                    case Truncated(status, body, declared, headers):
                        self._head(status, headers)
                        self.send_header("content-length", str(declared))
                        self.end_headers()
                        self.wfile.write(body)
                        self._close()
                    case Chunked(chunks, gap_s):
                        self._stream_head()
                        for chunk in chunks:
                            self._chunk(chunk)
                            time.sleep(gap_s)
                        self.wfile.write(b"0\r\n\r\n")
                    case DropAfter(first):
                        self._stream_head()
                        self._chunk(first)
                        self._close()
                    case StallAfter(first, seconds):
                        self._stream_head()
                        self._chunk(first)
                        time.sleep(seconds)
                        self._close()

        self._http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self._http.server_address[1]}"
        threading.Thread(target=self._http.serve_forever, daemon=True).start()

    def stop(self) -> None:
        self._http.shutdown()


def _refused_base() -> str:
    """An address where nothing listens: connecting is refused."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    return f"http://127.0.0.1:{port}"


# ---------------------------------------------------------------- running the adapters


def _build(scenario: Scenario, url: str) -> tuple[Any, Any]:
    """The adapter, and the client to close."""
    if scenario.adapter in ("stt", "tts"):
        http = openai.DefaultAsyncHttpxClient(trust_env=False)
        client = openai.AsyncOpenAI(
            api_key=BEARER if scenario.local else "none",
            base_url=url,
            http_client=http,
            timeout=scenario.client_timeout_s,
            max_retries=0,
        )
        if scenario.adapter == "stt":
            return OpenAISpeechToText(client), http
        return (
            OpenAITextToSpeech(
                client,
                extra_body=scenario.extra_body,
                speed_factor=scenario.speed_factor,
                model_aliases=scenario.aliases,
            ),
            http,
        )
    http = httpx2.AsyncClient(timeout=scenario.client_timeout_s, trust_env=False)
    match scenario.adapter:
        case "speaches":
            return SpeachesServer(http, url), http
        case "whispercpp":
            return WhisperCppSpeechToText(http, url, scenario.models_root), http
        case "router":
            if scenario.aliases is None:
                return LlamaRouter(http, url, BEARER), http
            return LlamaRouter(http, url, BEARER, aliases=scenario.aliases), http
    raise SystemExit(f"no adapter {scenario.adapter}")


async def _outcome(adapter: Any, call: Call, base: str) -> dict[str, Any]:
    def error(problem: ProviderError) -> dict[str, Any]:
        return {
            "reason": problem.reason,
            "message": problem.message.replace(base, "{base}"),
            "unreachable": isinstance(problem, EngineUnreachable),
        }

    audio = b""
    try:
        match call.op:
            case "transcribe":
                return {"text": await adapter.transcribe(call.wav, call.model, call.timeout_s)}
            case "synthesize":
                voice = call.voice
                choice = VoiceChoice(voice.model, voice.voice, voice.speed, voice.sample_rate_hz)
                async for chunk in adapter.synthesize(call.text, choice):
                    if len(chunk) % 2 or not chunk:
                        raise SystemExit(f"a chunk of {len(chunk)} bytes")
                    audio += chunk
                return {"audio": list(audio), "error": None}
            case "status":
                found = (await adapter.status(call.model)).model_dump()
                found["base_url"] = found["base_url"].replace(base, "{base}")
                if found["detail"] is not None:
                    found["detail"] = found["detail"].replace(base, "{base}")
                return {"status": found}
            case "installed":
                found = await adapter.installed()
                others = sorted(repr(model) for model in found if not isinstance(model, str))
                listed = {"models": sorted(model for model in found if isinstance(model, str))}
                return listed | ({"not_strings": others} if others else {})
            case "voices":
                return {
                    "voices": [voice.model_dump() for voice in await adapter.voices(call.model)]
                }
            case "unload":
                await adapter.unload(call.model)
                return {"done": True}
            case "load":
                await adapter.load(call.model)
                return {"done": True}
            case "is_speaches":
                return {"value": await adapter.is_speaches()}
            case "running":
                return {"value": await adapter.running()}
    except ProviderError as problem:
        if call.op == "synthesize":
            return {"audio": list(audio), "error": error(problem)}
        return {"error": error(problem)}
    except Exception as escaped:  # what left the adapter is the record
        if call.op == "synthesize":
            return {"audio": list(audio), "escaped": type(escaped).__name__}
        return {"escaped": type(escaped).__name__}
    raise SystemExit(f"no call {call.op}")


async def record(server: Server, scenario: Scenario) -> dict[str, Any]:
    server.requests = []
    server.answers = scenario.answers
    base = _refused_base() if scenario.refused else server.base
    saved = {name: getattr(whispercpp, name) for name in scenario.patched}
    for name, seconds in scenario.patched.items():
        setattr(whispercpp, name, seconds)
    adapter, http = _build(scenario, base + scenario.base)
    try:
        outcomes = [await _outcome(adapter, call, base) for call in scenario.calls]
    finally:
        await http.aclose()
        for name, seconds in saved.items():
            setattr(whispercpp, name, seconds)
    if scenario.refused and server.requests:
        raise SystemExit("a refused scenario reached the server")
    return {
        **scenario.setup(),
        "calls": [call.to_json() for call in scenario.calls],
        "answers": [to_json(answer) for answer in scenario.answers],
        "requests": server.requests,
        "outcomes": outcomes,
    }


async def main() -> None:
    for name in list(os.environ):
        if name.startswith("OPENAI_"):
            del os.environ[name]
    server = Server()
    try:
        scenarios = {name: await record(server, s) for name, s in SCENARIOS.items()}
    finally:
        server.stop()
    golden = {
        "versions": {name: version(name) for name in ("openai", "httpx2")},
        "bearer": BEARER,
        "scenarios": scenarios,
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    asyncio.run(main())
