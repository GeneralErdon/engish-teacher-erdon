"""Record `chat_adapters.json`: what the Python api's chat adapters (`vt_api.adapters`, the
official `openai` and `anthropic` SDKs over httpx2) put on the wire and make of what comes back,
for `services/api/tests/chat_adapters.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_chat_adapters.py

A local HTTP server serves canned answers; the real `SdkChatModelFactory`, on the clients
production gave it (`DefaultAsyncHttpxClient`, here without a proxy), talks to it. The variables
the SDKs read (`OPENAI_*`, `ANTHROPIC_*`) are removed first.

The sections:
- `sdks`: the versions recorded.
- `key`: the API key the scenarios send (`""` in a call means none: the factory sends `none`).
- `scenarios`: each one runs `calls` in order on one factory and records:
  - the setup: `retries` (0, or 1 as in production), `timeout_s`, and `local_router`, the path of
    the local router's base URL on the server (`null`: a factory without one);
  - `calls`: the provider (`kind`, `base`: the path of its base URL on the server, `key`) and
    `stream` (with `messages` and `max_tokens`) or `list`;
  - `answers`: what the server answers, in turn, the last one repeated: `status`, `headers` and
    `body` (or `body_repeated`, `[text, times]` pairs joined: a body too long to write out); or
    `delay_s` then `then`; `drop_after` (a chunked event stream that sends this and
    closes the connection); `stall_after` (one that sends this, then nothing for `seconds`);
    `close` (the connection closes without an answer);
  - `attempts`: how many requests reached the server;
  - `requests`, for the scenarios about the wire only: every request that reached the server, in
    order: `method`, `path`, `query`, `headers` and `body` (JSON, `null` for none). The headers
    leave out the transport's (`host`, `content-length`, `accept-encoding`, `connection`) and the
    SDKs' own (`user-agent`, `x-stainless-*`), which the Rust api does not send;
  - `outcomes`, one per call: the text chunks streamed (`chunks`) or the models listed
    (`models`), then `error`, the `ProviderError` raised (`reason`, `message`; `null` for none),
    or `escaped`, the type of another exception that left the adapter. `{base}` in a message
    stands for the server's address, `http://127.0.0.1:<port>`;
  - `rust_prints_raw`, on `repr_unassigned` only: a deliberate, ledgered difference. Python's
    `repr()` escapes code points that Unicode has not assigned (category Cn); the Rust api prints
    them as they are, since escaping them needs Unicode's tables (it does escape the
    non-characters, U+FDD0 to U+FDEF and the last two of every plane). Python's message is still
    the one recorded; the recorder stops if Python prints one of these characters raw, or if one
    of them is a non-character.
- `sse`: bodies cut into network chunks (a string is UTF-8 text, a list is raw bytes) and the
  events that both SDKs' decoders read from them (`event`, `data`). The recorder stops if the two
  SDKs disagree.

The key is structured, not random, so gitleaks has nothing to flag.
"""

import asyncio
import json
import os
import socket
import threading
import time
import unicodedata
from collections.abc import AsyncIterator, Sequence
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.metadata import version
from pathlib import Path
from typing import Any, Literal

import anthropic
import openai
from anthropic._streaming import SSEDecoder as AnthropicSSEDecoder
from openai._streaming import SSEDecoder as OpenAISSEDecoder
from pydantic import SecretStr

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.domain.llm import ChatMessage, ProviderConfig, ProviderError
from vt_contracts.llm import ProviderKind

OUTPUT = Path(__file__).with_name("chat_adapters.json")

KEY = "sk-test-" + "0000-1111-2222"
MODEL = "the-model"
ROUTER = "/v1"
"""The local router's base URL is the server's, under this path."""
ELSEWHERE = "/elsewhere/v1"
"""Another OpenAI-compatible server, on the same address."""

CONVERSATION = [
    ChatMessage("system", "You are an English teacher."),
    ChatMessage("user", "Hi!"),
    ChatMessage("assistant", "Hello! How are you?"),
    ChatMessage("user", "Fine, thanks."),
]
TWO_SYSTEM_PROMPTS = [
    ChatMessage("system", "You are an English teacher."),
    ChatMessage("user", "Hi!"),
    ChatMessage("system", "Answer in one sentence."),
    ChatMessage("user", "How are you?"),
]
HI = [ChatMessage("user", "Hi")]

_LEFT_OUT_HEADERS = {"host", "content-length", "accept-encoding", "connection", "user-agent"}

# ---------------------------------------------------------------- answers


@dataclass(frozen=True, slots=True)
class Respond:
    status: int
    body: str = ""
    headers: dict[str, str] = field(default_factory=dict)
    repeated: tuple[tuple[str, int], ...] = ()
    """In place of `body`: these texts, each repeated, joined."""

    @property
    def text(self) -> str:
        return "".join(part * times for part, times in self.repeated) or self.body


@dataclass(frozen=True, slots=True)
class Delay:
    seconds: float
    then: Respond


@dataclass(frozen=True, slots=True)
class DropAfter:
    first: str


@dataclass(frozen=True, slots=True)
class StallAfter:
    first: str
    seconds: float


@dataclass(frozen=True, slots=True)
class Close:
    pass


type Answer = Respond | Delay | DropAfter | StallAfter | Close


def to_json(answer: Answer) -> dict[str, Any]:
    match answer:
        case Respond(status, body, headers, repeated) if repeated:
            parts = [[part, times] for part, times in repeated]
            return {"status": status, "headers": headers, "body_repeated": parts}
        case Respond(status, body, headers):
            return {"status": status, "headers": headers, "body": body}
        case Delay(seconds, then):
            return {"delay_s": seconds, "then": to_json(then)}
        case DropAfter(first):
            return {"drop_after": first}
        case StallAfter(first, seconds):
            return {"stall_after": first, "seconds": seconds}
        case Close():
            return {"close": True}


def sse(events: Sequence[tuple[str | None, object]]) -> Respond:
    """An event stream, as `test_chat_adapters.py` writes it."""
    lines = []
    for event, data in events:
        if event:
            lines.append(f"event: {event}")
        lines.append(f"data: {data if isinstance(data, str) else json.dumps(data)}")
        lines.append("")
    return Respond(200, "\n".join(lines) + "\n", {"content-type": "text/event-stream"})


def as_json(status: int, body: object, headers: dict[str, str] | None = None) -> Respond:
    return Respond(
        status, json.dumps(body), {"content-type": "application/json", **(headers or {})}
    )


def text(status: int, body: str) -> Respond:
    return Respond(status, body, {"content-type": "text/plain"})


def openai_chunk(delta: dict[str, Any], finish: str | None = None) -> dict[str, Any]:
    return {
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": MODEL,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }


OPENAI_REPLY = sse(
    [
        (None, openai_chunk({"role": "assistant", "content": "Great"})),
        (None, openai_chunk({"content": " to hear!"})),
        (None, {**openai_chunk({}, "stop"), "choices": []}),  # usage-only chunk
        (None, openai_chunk({}, "stop")),
        (None, "[DONE]"),
    ]
)
OPENAI_HI = sse([(None, openai_chunk({"content": "Hi"})), (None, "[DONE]")])

MESSAGE_START = {
    "type": "message_start",
    "message": {
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": MODEL,
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    },
}


def block_start(index: int, block: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    return (
        "content_block_start",
        {"type": "content_block_start", "index": index, "content_block": block},
    )


def block_delta(index: int, delta: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    return ("content_block_delta", {"type": "content_block_delta", "index": index, "delta": delta})


def text_delta(index: int, value: str) -> tuple[str, dict[str, Any]]:
    return block_delta(index, {"type": "text_delta", "text": value})


ANTHROPIC_REPLY = sse(
    [
        ("message_start", MESSAGE_START),
        block_start(0, {"type": "thinking", "thinking": "", "signature": ""}),
        block_delta(0, {"type": "thinking_delta", "thinking": "The learner is fine."}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        block_start(1, {"type": "text", "text": ""}),
        text_delta(1, "Glad"),
        text_delta(1, " to hear it."),
        ("content_block_stop", {"type": "content_block_stop", "index": 1}),
        (
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                "usage": {"output_tokens": 12},
            },
        ),
        ("message_stop", {"type": "message_stop"}),
    ]
)
ANTHROPIC_START = [
    ("message_start", MESSAGE_START),
    block_start(0, {"type": "text", "text": ""}),
    text_delta(0, "Hel"),
]


def model_page(ids: Sequence[str], *, has_more: bool) -> Respond:
    data = [
        {"id": i, "type": "model", "display_name": i, "created_at": "2026-01-01T00:00:00Z"}
        for i in ids
    ]
    return as_json(
        200, {"data": data, "has_more": has_more, "first_id": ids[0], "last_id": ids[-1]}
    )


def openai_list(*model_ids: str) -> Respond:
    data = [{"id": i, "object": "model", "created": 0, "owned_by": "g"} for i in model_ids]
    return as_json(200, {"object": "list", "data": data})


def llama_error(status: int, message: str, kind: str = "server_error") -> Respond:
    """An error as llama.cpp's server writes it."""
    return as_json(status, {"error": {"code": status, "message": message, "type": kind}})


OLLAMA_TAGS = as_json(
    200,
    {
        "models": [
            {"name": "gpt-oss:120b", "size": 1},
            {"name": "gemma4:31b", "size": 2},
            {"name": "gemma4:31b", "size": 2},
        ]
    },
)
OPENAI_ERROR = {"error": {"message": "nope", "type": "x"}}
ANTHROPIC_ERROR = {"type": "error", "error": {"type": "x", "message": "nope"}}
LONG_DETAIL = {
    "error": {
        "message": "Your request was refused: "
        + "the café's naïve résumé → is too long; " * 12
        + "the end.",
        "type": "invalid_request_error",
    }
}
MEMORY_ERRORS = {
    "memory": "ggml_vulkan: Device memory allocation of size 7516192768 failed.",
    "alloc": "llama_model_load: error loading model: unable to allocate Vulkan0 buffer",
    "long_message": "error loading model: "
    + "/home/José Pérez/.local/share/voice-tutor/models/" * 6
    + "gemma-3-12b-it-Q4_K_M.gguf: out of device memory",
    "failed_to_load": "model name=gemma-3-12b-it failed to load",
}
OTHER_ROUTER_ERRORS = {
    "401": llama_error(401, "Invalid API Key", "authentication_error"),
    "context": llama_error(
        400,
        "the request exceeds the available context size, try increasing it",
        "exceed_context_size_error",
    ),
    "500": llama_error(500, "an internal error"),
}
OPENAI_FIRST_CHUNK = "data: " + json.dumps(openai_chunk({"content": "Hel"})) + "\n\n"
ANTHROPIC_FIRST_CHUNK = "".join(
    f"event: {event}\ndata: {json.dumps(data)}\n\n" for event, data in ANTHROPIC_START
)

REPR_BODIES: dict[str, str] = {
    # Floats: the shortest digits, scientific below 1e-4 and from 1e16.
    "float_1e16": '{"v": 1e16}',
    "float_below_1e16": '{"v": 9999999999999998.0}',
    "float_1e_5": '{"v": 1e-5}',
    "float_0_0001": '{"v": 0.0001}',
    "float_big": '{"v": 123456789012345680.0}',
    "float_negative_zero": '{"v": -0.0}',
    "float_1e300": '{"v": 1e300}',
    "float_smallest": '{"v": 5e-324}',
    "float_sum": '{"v": 0.30000000000000004}',
    "float_written_otherwise": '{"v": [1.0, 100.0, 1E2, -2.50, 1e22, 12345.678, 1.5e-7]}',
    # What Python's `json` reads beyond the standard: inf, nan.
    "float_huge_exponent": '{"v": [1e400, -1e400]}',
    "float_nan_and_infinity": '{"v": [NaN, Infinity, -Infinity]}',
    # Integers: Python's are unbounded.
    "ints": '{"v": [0, -0, -1, 9223372036854775807, -9223372036854775808, 18446744073709551615]}',
    "int_beyond_u64": '{"v": 18446744073709551616}',
    "int_below_i64": '{"v": -9223372036854775809}',
    "int_huge": '{"v": 123456789012345678901234567890}',
    # Strings: the quote, the escapes, what does not print.
    "both_quotes": '{"v": "it\'s \\"both\\""}',
    "single_quote_only": '{"it\'s": "it\'s"}',
    "double_quote_only": '{"v": "say \\"hi\\""}',
    "lone_backslash": '{"v": "\\\\"}',
    "key_escapes": '{"new\\nline": 1, "tab\\t": 2, "back\\\\slash": 3}',
    "controls": '{"v": "\\u0000\\u001b\\u007f\\u0085\\t\\n\\r\\b\\f"}',
    "separators": '{"v": "\\u00a0\\u1680\\u2000\\u2028\\u2029\\u202f\\u3000 end"}',
    "format_characters": '{"v": "\\u00ad\\u0600\\u200b\\u200e\\u2066\\ufeff\\udb40\\udc01"}',
    "private_use": '{"v": "\\ue000\\uf8ff\\udb80\\udc00\\udbff\\udffd"}',
    "unassigned": '{"v": "\\u0378\\ufdd0\\uffff\\udb40\\udc00\\udbff\\udfff"}',
    "printable": '{"v": "café → 🔑 e\\u0301 ж 中 ½ \\u00e9"}',
    "lone_surrogate": '{"v": "\\ud800"}',
    # Containers.
    "nested_empties": '{"a": {}, "b": [], "c": [{}, []], "d": "", "e": null, "f": [[[]]]}',
    "duplicate_keys": '{"a": 1, "b": 2, "a": 3}',
    "booleans_and_null": '{"t": true, "f": false, "n": null}',
    # A body that is one value.
    "top_number": "42",
    "top_float": "1.5",
    "top_true": "true",
    "top_null": "null",
    "top_array": '["a", "b\'", 1]',
    "top_string": '"just text"',
    # Stripped first, as Python's `str.strip` strips.
    "strip_unicode_spaces": '\u3000\u00a0{"a": 1}\u2028\u001c ',
}
"""Error bodies (a 400 to a Chat Completions stream) that stress the SDKs' message: Python's
`str()` of the parsed body."""

TEXT_BODIES: dict[str, str] = {
    "strip_text": "\u00a0 \u3000\u2028 plain words \u0085\u001c",
    "strip_to_nothing": "  \n\t\u3000 ",
    "not_quite_json": "{'single': 'quotes'}",
}
"""Error bodies that are no JSON: the stripped text, or `Error code: <status>` for none."""

RUST_PRINTS_RAW: dict[str, tuple[str, ...]] = {
    "unassigned": ("͸", "\U000e0000"),
}
"""The ruled difference, by `REPR_BODIES` name: unassigned code points (not non-characters)."""

JSON_BODIES: dict[str, str] = {
    # Numbers, as the scanner reads them: `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][-+]?[0-9]+)?`.
    "number_trailing_dot": '{"v": 1.}',
    "number_leading_dot": '{"v": .5}',
    "number_leading_zero": '{"v": 01}',
    "number_lone_minus": '{"v": -}',
    "number_exponent_without_digits": '{"v": 1e}',
    "number_exponent_sign_only": '{"v": 1e+}',
    "number_dot_then_exponent": '{"v": 1.e5}',
    "number_plus": '{"v": +1}',
    "number_upper_exponent_plus": '{"v": 1E+2}',
    "number_negative_zero_exponent": '{"v": -0e0}',
    "number_underflow": '{"v": [1e-400, -1e-400]}',
    "number_other_digits": '{"v": \N{ARABIC-INDIC DIGIT ONE}}',
    "number_nan_lower_case": '{"v": nan}',
    "number_minus_nan": '{"v": -NaN}',
    "number_infinity_and_more": '{"v": Infinityx}',
    "literal_capitalised": '{"v": True}',
    # Escapes.
    "escape_bad_hex": '{"v": "\\u12G4"}',
    "escape_short_hex": '{"v": "\\u12"}',
    "escape_unknown": '{"v": "\\x41"}',
    "escape_slash_and_controls": '{"v": "\\/\\b\\f"}',
    "surrogate_pair": '{"v": "\\ud83d\\ude00"}',
    "high_surrogate_then_not_low": '{"v": "\\ud800\\u0041"}',
    "high_surrogate_then_high": '{"v": "\\ud800\\ud800"}',
    "high_surrogate_then_bad_hex": '{"v": "\\ud800\\uzzzz"}',
    "low_surrogate_alone": '{"v": "\\udc00"}',
    "low_then_high_surrogate": '{"v": "\\udc00\\ud800"}',
    # Characters as they are in a string: no control character below U+0020.
    "raw_tab": '{"v": "a\tb"}',
    "raw_line_feed": '{"v": "a\nb"}',
    "raw_del_and_c1": '{"v": "a\x7fb\x85c"}',
    # Between the tokens, only space, tab, CR and LF.
    "whitespace_all_four": '{ \t\n\r"v" \t\n\r: \t\n\r1 \t\n\r}',
    "whitespace_form_feed": '{"v":\x0c1}',
    "whitespace_vertical_tab": '{"v":\x0b1}',
    "whitespace_no_break_space": '{"v":\N{NO-BREAK SPACE}1}',
    # Commas, and the end.
    "trailing_comma_object": '{"a": 1,}',
    "trailing_comma_array": "[1,]",
    "leading_comma_array": "[,1]",
    "missing_colon": '{"a" 1}',
    "data_after_the_value": '{"a": 1} x',
    "two_documents": '{"a": 1}{"b": 2}',
    "byte_order_mark": '\N{ZERO WIDTH NO-BREAK SPACE}{"a": 1}',
    # Keys.
    "duplicate_escaped_key": '{"a": 1, "\\u0061": 2}',
    "empty_key": '{"": 1}',
    "number_key": "{1: 2}",
}
"""Error bodies `json.loads` reads (Python's `str()` of the value) or refuses (the stripped
text)."""

DEEP = 100_000
"""Deeper than Python's `json` goes: it raised `RecursionError`, and the SDKs quoted the text."""
DEEP_BODIES: dict[str, tuple[tuple[str, int], ...]] = {
    "json_arrays_1000_deep": (("[", 1000), ("]", 1000)),
    "json_objects_1000_deep": (('{"a": ', 1000), ("1", 1), ("}", 1000)),
    "json_int_4300_digits": (('{"v": ', 1), ("7", 4300), ("}", 1)),
    "json_int_4301_digits": (('{"v": ', 1), ("7", 4301), ("}", 1)),
    "deep_arrays": (("[", DEEP), ("]", DEEP)),
    "deep_objects": (('{"a": ', DEEP), ("1", 1), ("}", DEEP)),
    "deep_unclosed": (("[", DEEP),),
}
"""Error bodies too long to write out: nesting, and integers at Python's 4300-digit limit."""


# ---------------------------------------------------------------- calls


@dataclass(frozen=True, slots=True)
class Call:
    kind: ProviderKind
    base: str
    action: Literal["stream", "list"]
    key: str = KEY
    messages: Sequence[ChatMessage] = ()
    max_tokens: int | None = None

    def to_json(self) -> dict[str, Any]:
        call: dict[str, Any] = {"kind": self.kind, "base": self.base, "key": self.key}
        if self.action == "stream":
            call["stream"] = {
                "messages": [{"role": m.role, "content": m.content} for m in self.messages],
                "max_tokens": self.max_tokens,
            }
        else:
            call["list"] = True
        return call


def stream(
    kind: ProviderKind,
    base: str,
    messages: Sequence[ChatMessage] = CONVERSATION,
    max_tokens: int | None = None,
    key: str = KEY,
) -> Call:
    return Call(kind, base, "stream", key, messages, max_tokens)


def listing(kind: ProviderKind, base: str, key: str = KEY) -> Call:
    return Call(kind, base, "list", key)


@dataclass(frozen=True, slots=True)
class Scenario:
    calls: list[Call]
    answers: list[Answer]
    retries: int = 0
    timeout_s: float = 30.0
    local_router: str | None = None
    rust_prints_raw: tuple[str, ...] = ()
    """The ruled difference: unassigned code points Python escapes and the Rust api does not."""


def both(kind: ProviderKind, base: str) -> list[Call]:
    return [stream(kind, base), listing(kind, base)]


SCENARIOS: dict[str, Scenario] = {
    # ------------------------------------------------ what goes on the wire
    "openai_stream": Scenario([stream("openai", "/v1", max_tokens=50)], [OPENAI_REPLY]),
    "gemini_stream_unlimited": Scenario([stream("gemini", "/openai")], [sse([(None, "[DONE]")])]),
    "gemini_models": Scenario(
        [listing("gemini", "/openai")],
        [openai_list("models/gemini-3.8-flash", "gemini-3.8-flash", "embedding-001")],
    ),
    "openai_zero_max_tokens": Scenario([stream("openai", "/v1", max_tokens=0)], [OPENAI_HI]),
    "openai_compatible_no_key_models": Scenario(
        [listing("openai_compatible", "/v1", key="")], [openai_list()]
    ),
    "openai_compatible_no_key_stream": Scenario(
        [stream("openai_compatible", "/v1", key="")], [OPENAI_HI]
    ),
    "ollama_models": Scenario([listing("ollama", "", key="")], [OLLAMA_TAGS]),
    "ollama_cloud_v1": Scenario(
        [listing("ollama_cloud", "/v1"), stream("ollama_cloud", "/v1")], [OLLAMA_TAGS, OPENAI_HI]
    ),
    "anthropic_stream": Scenario([stream("anthropic", "")], [ANTHROPIC_REPLY]),
    "anthropic_compatible_no_system": Scenario(
        [stream("anthropic_compatible", "/anthropic", HI, 64, key="")], [ANTHROPIC_REPLY]
    ),
    "anthropic_two_system_prompts": Scenario(
        [stream("anthropic", "", TWO_SYSTEM_PROMPTS)], [ANTHROPIC_REPLY]
    ),
    "anthropic_zero_max_tokens": Scenario(
        [stream("anthropic", "", max_tokens=0)], [ANTHROPIC_REPLY]
    ),
    "anthropic_models_paginated": Scenario(
        [listing("anthropic", "")],
        [
            model_page(["claude-sonnet-5-5", "claude-haiku-5-5"], has_more=True),
            model_page(["claude-opus-5-5"], has_more=False),
        ],
    ),
    "openai_trailing_slash": Scenario(
        [stream("openai", "/v1/"), listing("openai", "/v1/")], [OPENAI_HI, openai_list("gpt-5")]
    ),
    "anthropic_trailing_slash": Scenario(
        [stream("anthropic", "/"), listing("anthropic", "/")],
        [ANTHROPIC_REPLY, model_page(["claude-opus-5-5"], has_more=False)],
    ),
    "trailing_slash_in_messages": Scenario(
        [stream("openai", "/v1/"), stream("anthropic", "/")], [Close()]
    ),
    # ------------------------------------------------ what the adapters take from a reply
    "openai_reply_details": Scenario(
        [stream("openai", "/v1")],
        [
            sse(
                [
                    (None, openai_chunk({"role": "assistant", "content": ""})),
                    (None, openai_chunk({"content": None})),
                    (
                        None,
                        {
                            **openai_chunk({}),
                            "choices": [
                                {"index": 0, "delta": {"content": "A"}, "finish_reason": None},
                                {"index": 1, "delta": {"content": "B"}, "finish_reason": None},
                            ],
                        },
                    ),
                    (None, openai_chunk({"content": "C"})),
                    (None, "[DONE]"),
                    (None, openai_chunk({"content": "after the end"})),
                ]
            )
        ],
    ),
    "anthropic_reply_details": Scenario(
        [stream("anthropic", "")],
        [
            sse(
                [
                    ("message_start", MESSAGE_START),
                    ("ping", {"type": "ping"}),
                    block_start(0, {"type": "tool_use", "id": "t1", "name": "f", "input": {}}),
                    block_delta(0, {"type": "input_json_delta", "partial_json": "{}"}),
                    block_delta(1, {"type": "signature_delta", "signature": "c2ln"}),
                    text_delta(2, "One"),
                    text_delta(2, ""),
                    text_delta(2, " two"),
                    ("message_stop", {"type": "message_stop"}),
                ]
            )
        ],
    ),
    # ------------------------------------------------ HTTP errors
    **{
        f"openai_http_{status}": Scenario(both("openai", "/v1"), [as_json(status, OPENAI_ERROR)])
        for status in (400, 401, 403, 404, 429, 503)
    },
    **{
        f"anthropic_http_{status}": Scenario(
            both("anthropic", ""), [as_json(status, ANTHROPIC_ERROR)]
        )
        for status in (400, 401, 529)
    },
    "openai_400_text": Scenario(both("openai", "/v1"), [text(400, "  plain words\n")]),
    "openai_400_empty": Scenario(both("openai", "/v1"), [Respond(400)]),
    "openai_400_json_string": Scenario(both("openai", "/v1"), [as_json(400, "just a string")]),
    "openai_400_json_values": Scenario(
        both("openai", "/v1"),
        [
            as_json(
                400,
                {
                    "error": {
                        "message": 'it\'s "quoted"\tand\\slashed\n',
                        "param": None,
                        "ok": True,
                        "no": False,
                        "n": 1.5,
                        "i": 3,
                        "list": [1, "two", {}],
                        "unicode": "café →",
                    }
                },
            )
        ],
    ),
    "openai_400_long_detail": Scenario(both("openai", "/v1"), [as_json(400, LONG_DETAIL)]),
    "openai_500_key_echoed": Scenario(
        both("openai", "/v1"),
        [as_json(500, {"error": {"message": f"Incorrect API key provided: {KEY}.", "type": "x"}})],
    ),
    "openai_400_key_echoed_as_text": Scenario(both("openai", "/v1"), [text(400, f"bad key {KEY}")]),
    "openai_401_key_echoed": Scenario(
        both("openai", "/v1"), [as_json(401, {"error": {"message": f"bad key {KEY}"}})]
    ),
    "anthropic_400_text": Scenario(both("anthropic", ""), [text(400, "plain words")]),
    "ollama_tags_401_text": Scenario([listing("ollama_cloud", "")], [text(401, "unauthorized")]),
    "ollama_tags_500_json": Scenario(
        [listing("ollama_cloud", "")],
        [as_json(500, {"error": f"model runner crashed for {KEY}"})],
    ),
    # ------------------------------------------------ errors in a 200's stream
    "openai_mid_stream_error": Scenario(
        [stream("openai", "/v1")],
        [
            sse(
                [
                    (None, openai_chunk({"role": "assistant", "content": "Hel"})),
                    (None, {"error": {"message": f"boom for {KEY}", "type": "server_error"}}),
                    (None, openai_chunk({"content": "lo"})),
                    (None, "[DONE]"),
                ]
            )
        ],
    ),
    "anthropic_mid_stream_error": Scenario(
        [stream("anthropic", "")],
        [
            sse(
                [
                    *ANTHROPIC_START,
                    (
                        "error",
                        {
                            "type": "error",
                            "error": {"type": "overloaded_error", "message": "Overloaded"},
                        },
                    ),
                    text_delta(0, "lo"),
                ]
            )
        ],
    ),
    "anthropic_mid_stream_error_with_key": Scenario(
        [stream("anthropic", "")],
        [
            sse(
                [
                    *ANTHROPIC_START,
                    ("error", {"type": "error", "error": {"type": "x", "message": f"bad {KEY}"}}),
                ]
            )
        ],
    ),
    "anthropic_mid_stream_error_text": Scenario(
        [stream("anthropic", "")], [sse([*ANTHROPIC_START, ("error", "the server broke")])]
    ),
    "openai_200_not_an_event_stream": Scenario(
        [stream("openai", "/v1")],
        [
            as_json(
                200,
                {
                    "id": "c1",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hi"}}],
                },
            )
        ],
    ),
    "anthropic_200_not_an_event_stream": Scenario(
        [stream("anthropic", "")],
        [Respond(200, "<html><body>Hello</body></html>", {"content-type": "text/html"})],
    ),
    "openai_dropped_after_first_chunk": Scenario(
        [stream("openai", "/v1")], [DropAfter(OPENAI_FIRST_CHUNK)]
    ),
    "anthropic_dropped_after_first_chunk": Scenario(
        [stream("anthropic", "")], [DropAfter(ANTHROPIC_FIRST_CHUNK)]
    ),
    # ------------------------------------------------ timeouts
    "openai_stream_times_out": Scenario(
        [stream("openai", "/v1")], [Delay(1.0, OPENAI_HI)], timeout_s=0.3
    ),
    "anthropic_models_time_out": Scenario(
        [listing("anthropic", "")], [Delay(1.0, model_page(["m"], has_more=False))], timeout_s=0.3
    ),
    "openai_mid_stream_stall": Scenario(
        [stream("openai", "/v1")], [StallAfter(OPENAI_FIRST_CHUNK, 1.0)], timeout_s=0.3
    ),
    "anthropic_mid_stream_stall": Scenario(
        [stream("anthropic", "")], [StallAfter(ANTHROPIC_FIRST_CHUNK, 1.0)], timeout_s=0.3
    ),
    # ------------------------------------------------ the local router
    **{
        f"router_{name}": Scenario(
            [stream("openai_compatible", ROUTER), stream("openai_compatible", ELSEWHERE)],
            [llama_error(500, message)],
            local_router=ROUTER,
        )
        for name, message in MEMORY_ERRORS.items()
    },
    **{
        f"router_other_{name}": Scenario(
            [stream("openai_compatible", ROUTER)], [answer], local_router=ROUTER
        )
        for name, answer in OTHER_ROUTER_ERRORS.items()
    },
    # ------------------------------------------------ retries, as in production
    **{
        f"retry_openai_{status}": Scenario(
            [stream("openai", "/v1")], [as_json(status, OPENAI_ERROR)], retries=1
        )
        for status in (400, 404, 408, 409, 429, 500, 503)
    },
    "retry_openai_503_then_200": Scenario(
        [stream("openai", "/v1")], [as_json(503, OPENAI_ERROR), OPENAI_REPLY], retries=1
    ),
    "retry_openai_400_should_retry_true": Scenario(
        [stream("openai", "/v1")],
        [as_json(400, OPENAI_ERROR, {"x-should-retry": "true"})],
        retries=1,
    ),
    "retry_openai_503_should_retry_false": Scenario(
        [stream("openai", "/v1")],
        [as_json(503, OPENAI_ERROR, {"x-should-retry": "false"})],
        retries=1,
    ),
    "retry_openai_closed_without_answer": Scenario([stream("openai", "/v1")], [Close()], retries=1),
    "retry_openai_models_503_then_200": Scenario(
        [listing("openai", "/v1")], [as_json(503, OPENAI_ERROR), openai_list("gpt-5")], retries=1
    ),
    "retry_openai_not_after_the_first_byte": Scenario(
        [stream("openai", "/v1")], [DropAfter(OPENAI_FIRST_CHUNK)], retries=1
    ),
    "retry_anthropic_529": Scenario(
        [stream("anthropic", "")], [as_json(529, ANTHROPIC_ERROR)], retries=1
    ),
    "retry_anthropic_529_then_200": Scenario(
        [stream("anthropic", "")], [as_json(529, ANTHROPIC_ERROR), ANTHROPIC_REPLY], retries=1
    ),
    "retry_anthropic_400_should_retry_true": Scenario(
        [stream("anthropic", "")],
        [as_json(400, ANTHROPIC_ERROR, {"x-should-retry": "true"})],
        retries=1,
    ),
    "retry_anthropic_529_should_retry_false": Scenario(
        [stream("anthropic", "")],
        [as_json(529, ANTHROPIC_ERROR, {"x-should-retry": "false"})],
        retries=1,
    ),
    "retry_anthropic_closed_without_answer": Scenario(
        [stream("anthropic", "")], [Close()], retries=1
    ),
    "retry_anthropic_models_529": Scenario(
        [listing("anthropic", "")], [as_json(529, ANTHROPIC_ERROR)], retries=1
    ),
    "retry_ollama_tags_503": Scenario(
        [listing("ollama", "", key="")], [text(503, "busy")], retries=1
    ),
    "retry_ollama_tags_closed_without_answer": Scenario(
        [listing("ollama", "", key="")], [Close()], retries=1
    ),
    # ------------------------------------------------ the audit: messages
    **{
        f"repr_{name}": Scenario(
            [stream("openai", "/v1")],
            [Respond(400, body, {"content-type": "application/json"})],
            rust_prints_raw=RUST_PRINTS_RAW.get(name, ()),
        )
        for name, body in REPR_BODIES.items()
    },
    **{
        f"json_{name}": Scenario(
            [stream("openai", "/v1")],
            [Respond(400, body, {"content-type": "application/json"})],
        )
        for name, body in JSON_BODIES.items()
    },
    **{
        name: Scenario(
            [stream("openai", "/v1")],
            [Respond(400, headers={"content-type": "application/json"}, repeated=parts)],
        )
        for name, parts in DEEP_BODIES.items()
    },
    "deep_in_an_anthropic_error_event": Scenario(
        [stream("anthropic", "")],
        [
            Respond(
                200,
                headers={"content-type": "text/event-stream"},
                repeated=(
                    (ANTHROPIC_FIRST_CHUNK + "event: error\ndata: ", 1),
                    ("[", DEEP),
                    ("]", DEEP),
                    ("\n\n", 1),
                ),
            )
        ],
    ),
    **{
        f"text_{name}": Scenario(
            [stream("openai", "/v1")],
            [Respond(400, body, {"content-type": "text/plain; charset=utf-8"})],
        )
        for name, body in TEXT_BODIES.items()
    },
    "key_with_a_line_break": Scenario(
        [
            stream("openai", "/v1", key="bad\nkey-0000-1111"),
            listing("anthropic", "", key="bad\nkey-0000-1111"),
        ],
        [OPENAI_HI],
    ),
    # ------------------------------------------------ the audit: streams
    "openai_done_prefix": Scenario(
        [stream("openai", "/v1")],
        [
            sse(
                [
                    (None, openai_chunk({"content": "Hi"})),
                    (None, "[DONE] and more"),
                    (None, openai_chunk({"content": " after"})),
                ]
            )
        ],
    ),
    "openai_error_null_is_no_error": Scenario(
        [stream("openai", "/v1")],
        [
            sse(
                [
                    (None, {**openai_chunk({"content": "Hi"}), "error": None}),
                    (None, {**openai_chunk({"content": "!"}), "error": {}}),
                    (None, "[DONE]"),
                ]
            )
        ],
    ),
    "openai_mid_stream_error_string": Scenario(
        [stream("openai", "/v1")],
        [sse([(None, openai_chunk({"content": "Hel"})), (None, {"error": "boom"})])],
    ),
    "openai_data_not_json": Scenario(
        [stream("openai", "/v1")],
        [
            sse(
                [
                    (None, openai_chunk({"content": "Hel"})),
                    (None, "not json"),
                    (None, openai_chunk({"content": "lo"})),
                    (None, "[DONE]"),
                ]
            )
        ],
    ),
    "anthropic_data_not_json": Scenario(
        [stream("anthropic", "")],
        [sse([*ANTHROPIC_START, ("content_block_delta", "not json"), text_delta(0, "lo")])],
    ),
    "anthropic_error_event_empty": Scenario(
        [stream("anthropic", "")], [sse([*ANTHROPIC_START, ("error", "")])]
    ),
    "anthropic_error_event_json_string": Scenario(
        [stream("anthropic", "")], [sse([*ANTHROPIC_START, ("error", '"overloaded"')])]
    ),
    "anthropic_unnamed_events_ignored": Scenario(
        [stream("anthropic", "")],
        [sse([(None, data) for _event, data in [*ANTHROPIC_START, text_delta(0, "lo")]])],
    ),
    "anthropic_text_after_message_stop": Scenario(
        [stream("anthropic", "")],
        [
            sse(
                [
                    *ANTHROPIC_START,
                    ("message_stop", {"type": "message_stop"}),
                    text_delta(0, "lo"),
                ]
            )
        ],
    ),
    # ------------------------------------------------ the audit: requests and lists
    "anthropic_empty_system_prompt": Scenario(
        [stream("anthropic", "", [ChatMessage("system", ""), *HI])], [ANTHROPIC_REPLY]
    ),
    "anthropic_two_empty_system_prompts": Scenario(
        [stream("anthropic", "", [ChatMessage("system", ""), ChatMessage("system", ""), *HI])],
        [ANTHROPIC_REPLY],
    ),
    "anthropic_models_duplicates": Scenario(
        [listing("anthropic", "")],
        [
            model_page(["claude-b", "claude-a"], has_more=True),
            model_page(["claude-a", "claude-c"], has_more=False),
        ],
    ),
    "anthropic_models_odd_after_id": Scenario(
        [listing("anthropic", "")],
        [
            model_page(["claude-a", "a b+c/d?é&x=1#y"], has_more=True),
            model_page(["claude-z"], has_more=False),
        ],
    ),
    "anthropic_models_has_more_without_last_id": Scenario(
        [listing("anthropic", "")],
        [
            as_json(200, {"data": [], "has_more": True, "first_id": None, "last_id": None}),
            model_page(["never-asked"], has_more=False),
        ],
    ),
    "openai_models_redirected": Scenario(
        [listing("openai", "/v1")],
        [Respond(302, "", {"location": "/v2/models"}), openai_list("gpt-5")],
    ),
    "anthropic_stream_redirected": Scenario(
        [stream("anthropic", "")],
        [Respond(307, "", {"location": "/v2/messages"}), ANTHROPIC_REPLY],
    ),
    "openai_models_200_not_json": Scenario(
        [listing("openai", "/v1")],
        [Respond(200, "<html>Hello</html>", {"content-type": "text/html"})],
    ),
    "anthropic_models_200_not_json": Scenario(
        [listing("anthropic", "")],
        [Respond(200, "<html>Hello</html>", {"content-type": "text/html"})],
    ),
    "ollama_tags_200_not_json": Scenario(
        [listing("ollama", "", key="")],
        [Respond(200, "<html>Hello</html>", {"content-type": "text/html"})],
    ),
    "openai_models_200_without_data": Scenario([listing("openai", "/v1")], [as_json(200, {})]),
    "anthropic_models_200_without_data": Scenario([listing("anthropic", "")], [as_json(200, {})]),
    "ollama_tags_200_without_models": Scenario([listing("ollama", "", key="")], [as_json(200, {})]),
    "retry_openai_400_should_retry_upper_case": Scenario(
        [stream("openai", "/v1")],
        [as_json(400, OPENAI_ERROR, {"x-should-retry": "TRUE"})],
        retries=1,
    ),
    "retry_openai_times_out": Scenario(
        [stream("openai", "/v1")], [Delay(1.0, OPENAI_HI)], retries=1, timeout_s=0.3
    ),
    "retry_openai_not_after_a_stall": Scenario(
        [stream("openai", "/v1")], [StallAfter(OPENAI_FIRST_CHUNK, 1.0)], retries=1, timeout_s=0.3
    ),
    "retry_openai_503_should_retry_other": Scenario(
        [stream("openai", "/v1")],
        [as_json(503, OPENAI_ERROR, {"x-should-retry": "no"})],
        retries=1,
    ),
}

WIRE = {
    "openai_stream",
    "gemini_stream_unlimited",
    "gemini_models",
    "openai_zero_max_tokens",
    "openai_compatible_no_key_models",
    "openai_compatible_no_key_stream",
    "ollama_models",
    "ollama_cloud_v1",
    "anthropic_stream",
    "anthropic_compatible_no_system",
    "anthropic_two_system_prompts",
    "anthropic_zero_max_tokens",
    "anthropic_models_paginated",
    "openai_trailing_slash",
    "anthropic_trailing_slash",
    "anthropic_empty_system_prompt",
    "anthropic_two_empty_system_prompts",
    "anthropic_models_duplicates",
    "anthropic_models_odd_after_id",
    "anthropic_models_has_more_without_last_id",
    "openai_models_redirected",
    "anthropic_stream_redirected",
}
"""The scenarios whose requests are recorded."""

# ---------------------------------------------------------------- the server


class Server:
    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self.answers: list[Answer] = []
        server = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self) -> None:
                self._serve()

            def do_POST(self) -> None:
                self._serve()

            def log_message(self, format: str, *args: object) -> None:
                pass

            def _serve(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                raw = self.rfile.read(length) if length else b""
                path, _, query = self.path.partition("?")
                headers = {
                    name.lower(): value
                    for name, value in self.headers.items()
                    if name.lower() not in _LEFT_OUT_HEADERS
                    and not name.lower().startswith("x-stainless-")
                }
                server.requests.append(
                    {
                        "method": self.command,
                        "path": path,
                        "query": query,
                        "headers": dict(sorted(headers.items())),
                        "body": json.loads(raw) if raw else None,
                    }
                )
                answers = server.answers
                try:
                    self._answer(answers[min(len(server.requests), len(answers)) - 1])
                except BrokenPipeError, ConnectionResetError:
                    self.close_connection = True  # the client gave up waiting: a timeout

            def _stream_head(self) -> None:
                self.send_response(200)
                self.send_header("content-type", "text/event-stream")
                self.send_header("transfer-encoding", "chunked")
                self.end_headers()

            def _chunk(self, data: str) -> None:
                raw = data.encode()
                self.wfile.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
                self.wfile.flush()

            def _close(self) -> None:
                self.connection.shutdown(socket.SHUT_RDWR)
                self.close_connection = True

            def _answer(self, answer: Answer) -> None:
                match answer:
                    case Respond(status, _body, headers):
                        raw = answer.text.encode()
                        self.send_response(status)
                        for name, value in headers.items():
                            self.send_header(name, value)
                        self.send_header("content-length", str(len(raw)))
                        self.end_headers()
                        self.wfile.write(raw)
                    case Delay(seconds, then):
                        time.sleep(seconds)
                        self._answer(then)
                    case DropAfter(first):
                        self._stream_head()
                        self._chunk(first)
                        self._close()
                    case StallAfter(first, seconds):
                        self._stream_head()
                        self._chunk(first)
                        time.sleep(seconds)
                        self._close()
                    case Close():
                        self._close()

        self._http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self._http.server_address[1]}"
        threading.Thread(target=self._http.serve_forever, daemon=True).start()

    def stop(self) -> None:
        self._http.shutdown()


# ---------------------------------------------------------------- running the adapters


async def _outcome(factory: SdkChatModelFactory, call: Call, base: str) -> dict[str, Any]:
    provider = ProviderConfig(call.kind, base + call.base, MODEL, SecretStr(call.key))
    model = factory(provider)

    def error(problem: ProviderError) -> dict[str, str]:
        return {"reason": problem.reason, "message": problem.message.replace(base, "{base}")}

    if call.action == "list":
        try:
            return {"models": await model.list_models(), "error": None}
        except ProviderError as problem:
            return {"models": None, "error": error(problem)}
        except Exception as escaped:  # what left the adapter is the record
            return {"models": None, "escaped": type(escaped).__name__}
    chunks: list[str] = []
    try:
        async for chunk in model.stream(call.messages, max_tokens=call.max_tokens):
            chunks.append(chunk)
    except ProviderError as problem:
        return {"chunks": chunks, "error": error(problem)}
    except Exception as escaped:  # what left the adapter is the record
        return {"chunks": chunks, "escaped": type(escaped).__name__}
    return {"chunks": chunks, "error": None}


async def record(server: Server, name: str, scenario: Scenario) -> dict[str, Any]:
    server.requests = []
    server.answers = scenario.answers
    factory = SdkChatModelFactory(
        openai_http=openai.DefaultAsyncHttpxClient(trust_env=False),
        anthropic_http=anthropic.DefaultAsyncHttpxClient(trust_env=False),
        timeout_s=scenario.timeout_s,
        max_retries=scenario.retries,
        local_base_url=server.base + scenario.local_router if scenario.local_router else None,
        local_http=openai.DefaultAsyncHttpxClient(trust_env=False)
        if scenario.local_router
        else None,
    )
    try:
        outcomes = [await _outcome(factory, call, server.base) for call in scenario.calls]
    finally:
        await factory.aclose()
    recorded: dict[str, Any] = {
        "retries": scenario.retries,
        "timeout_s": scenario.timeout_s,
        "local_router": scenario.local_router,
        "calls": [call.to_json() for call in scenario.calls],
        "answers": [to_json(answer) for answer in scenario.answers],
        "attempts": len(server.requests),
    }
    if name in WIRE:
        recorded["requests"] = server.requests
    if scenario.rust_prints_raw:
        _check_ruled_difference(name, scenario.rust_prints_raw, outcomes)
        recorded["rust_prints_raw"] = list(scenario.rust_prints_raw)
    return {**recorded, "outcomes": outcomes}


def _check_ruled_difference(name: str, characters: Sequence[str], outcomes: list[Any]) -> None:
    """Each character is unassigned (not a non-character), and Python escaped it."""
    messages = " ".join(outcome["error"]["message"] for outcome in outcomes)
    for character in characters:
        point = ord(character)
        if unicodedata.category(character) != "Cn" or 0xFDD0 <= point <= 0xFDEF:
            raise SystemExit(f"{name}: U+{point:04X} is assigned or a non-character")
        if (point & 0xFFFE) == 0xFFFE:
            raise SystemExit(f"{name}: U+{point:04X} is a non-character")
        if repr(character)[1:-1] not in messages:
            raise SystemExit(f"{name}: Python prints U+{point:04X} raw now: drop the difference")


# ---------------------------------------------------------------- server-sent events

type Chunk = str | list[int]

SSE_CASES: list[tuple[str, list[Chunk]]] = [
    ("lf", ["data: a\n\ndata: b\n\n"]),
    ("crlf", ["data: a\r\n\r\ndata: b\r\n\r\n"]),
    ("cr", ["data: a\r\rdata: b\r\r"]),
    ("event_and_data", ['event: content_block_delta\ndata: {"x": 1}\n\n']),
    ("event_does_not_carry_over", ["event: ping\ndata: {}\n\ndata: plain\n\n"]),
    ("multi_line_data", ["data: first\ndata: second\ndata:\ndata: fourth\n\n"]),
    ("one_space_dropped", ["data:tight\n\ndata:  loose\n\ndata: trailing \n\n"]),
    ("colon_in_value", ['data: {"a": "b:c"}\n\n']),
    ("field_without_colon", ["data\n\n"]),
    ("comments", [": keep-alive\n\ndata: a\n: between\ndata: b\n\n"]),
    ("unknown_fields", ["foo: bar\ndata: a\nDATA: shouted\n\n"]),
    ("data_split_across_chunks", ["da", "ta: hel", "lo\n", "\n"]),
    ("blank_line_split_across_chunks", ["data: a\n", "\n", "data: b\n", "\n"]),
    ("crlf_split_across_chunks", ["data: a\r", "\ndata: b\r\n\r\n"]),
    ("crlf_blank_line_split", ["data: a\r\n\r", "\ndata: b\r\n\r\n"]),
    (
        "utf8_split_across_chunks",
        [list(b"data: caf\xc3"), list(b"\xa9 \xe2\x86"), list(b"\x92 ok\n\n")],
    ),
    ("one_byte_at_a_time", list("event: e\ndata: x\r\n\r\n")),
    ("no_blank_line_at_eof", ["data: a\n\ndata: b\n"]),
    ("no_line_end_at_eof", ["data: a\n\ndata: b"]),
    ("done", ["data: [DONE]\n\n"]),
    ("empty_body", []),
    ("only_blank_lines", ["\n\n\r\n\r\r"]),
    ("many_events_one_chunk", ["data: 1\n\ndata: 2\n\nevent: x\ndata: 3\n\n"]),
    # The last event id is kept across events: while it is set, a blank line makes an event.
    ("id_keeps_dispatching", ["id: 1\ndata: a\n\n\n\ndata: b\n\n"]),
    ("id_alone", ["id: 7\n\n"]),
    ("id_emptied", ["id: 1\n\nid:\n\n\n"]),
    ("id_with_nul_ignored", ["id: a\x00b\n\n"]),
    ("retry_alone", ["retry: 100\n\n"]),
    ("retry_not_a_number", ["retry: soon\n\n"]),
    ("empty_event_name", ["event:\ndata: x\n\nevent: \ndata: y\n\n"]),
    ("event_alone", ["event: ping\n\n"]),
    ("lf_then_cr_at_eof", ["data: a\n\r"]),
    ("other_line_breaks_kept", ["data: a\x0bb\x0cc\x1cd\u2028e\u0085f\n\n"]),
    ("byte_order_mark", ["\ufeffdata: a\n\ndata: b\n\n"]),
    ("space_before_colon", ["data : a\n\n"]),
]


async def _decode(decoder: Any, chunks: list[Chunk]) -> list[dict[str, str | None]]:
    async def body() -> AsyncIterator[bytes]:
        for chunk in chunks:
            yield chunk.encode() if isinstance(chunk, str) else bytes(chunk)

    return [{"event": e.event, "data": e.data} async for e in decoder.aiter_bytes(body())]


async def record_sse() -> list[dict[str, Any]]:
    cases = []
    for name, chunks in SSE_CASES:
        openai_events = await _decode(OpenAISSEDecoder(), chunks)
        anthropic_events = await _decode(AnthropicSSEDecoder(), chunks)
        if openai_events != anthropic_events:
            raise SystemExit(f"{name}: openai {openai_events} != anthropic {anthropic_events}")
        cases.append({"name": name, "chunks": chunks, "events": openai_events})
    return cases


async def main() -> None:
    for name in list(os.environ):
        if name.startswith(("OPENAI_", "ANTHROPIC_")):
            del os.environ[name]
    server = Server()
    try:
        scenarios = {name: await record(server, name, s) for name, s in SCENARIOS.items()}
    finally:
        server.stop()
    golden = {
        "sdks": {name: version(name) for name in ("openai", "anthropic", "httpx2")},
        "key": KEY,
        "scenarios": scenarios,
        "sse": await record_sse(),
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    asyncio.run(main())
