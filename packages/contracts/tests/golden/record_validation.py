"""Record `validation.json`: how the Python api answers each request body that gets a Rust
validator (`vt_contracts::validate::FromJson`), for `packages/contracts/tests/validation.rs`.

Run from the repository root, then commit both files:

    uv run python packages/contracts/tests/golden/record_validation.py

The api validates a JSON body the way FastAPI 0.154 does for a single body parameter:
`TypeAdapter(Model).validate_python(json.loads(raw), from_attributes=True)`, Python (lax) mode,
not JSON mode. Its 422 keeps only `loc`, `msg` and `type` of each error, prefixed by `"body"`
(`vt_api/http/errors.py`). The goldens keep `loc` relative to the body, as `FromJson` reports
it; the HTTP layer adds `"body"`.

Each case is `{"name", "input"}` plus either `"ok"`, the validated body as
`model_dump(mode="json")`, or `"errors"`, the issues in the order pydantic reports them.
"""

import json
from pathlib import Path
from typing import Any

from pydantic import BaseModel, TypeAdapter, ValidationError

from vt_contracts.learner import LearnerProfile
from vt_contracts.llm import (
    ProviderConnection,
    ProviderCreate,
    ProviderUpdate,
    TaskInput,
    TaskTestRequest,
)

OUTPUT = Path(__file__).with_name("validation.json")

type Case = tuple[str, Any]
"""A case's name and its input (any JSON value)."""

NOT_OBJECTS: list[Case] = [
    ("a JSON array instead of an object", [1, 2]),
    ("an empty JSON array", []),
    ("a JSON string instead of an object", "B1"),
    ("JSON null instead of an object", None),
    ("a JSON number instead of an object", 42),
    ("JSON true instead of an object", True),
]

LONG_HOST = "a" * 2100
"""A URL longer than the 2083 characters the schema documents: `AnyHttpUrl` does not cap it."""


def _url_cases(required: dict[str, Any]) -> list[Case]:
    """`base_url` as `BaseUrl` reads it: http(s) only, normalized, without the trailing `/`."""
    accepted = [
        ("a trailing slash is dropped", "http://localhost:11434/"),
        ("scheme and host are lowercased, the path is not", "HTTP://LocalHost:11434/V1/"),
        ("a bare host gets no slash", "https://example.com"),
        ("the default port is dropped", "http://localhost:80/"),
        ("every trailing slash is dropped", "https://api.example.com:443/v1//"),
        ("an IPv6 host", "http://[::1]:8080/"),
        ("an IPv4 host in short form", "http://1.2.3/"),
        ("an international host becomes punycode", "http://bücher.example/"),
        ("surrounding spaces are trimmed and inner ones escaped", " http://example.com/a b "),
        ("tabs and newlines are removed", "http://ex\tample.com/\n"),
        ("credentials are kept", "http://user:pass@host/"),
        ("the trailing slash of a query is dropped too", "http://example.com/?q=1/"),
        ("a fragment is kept", "http://example.com/#frag"),
        ("dot segments are resolved", "http://example.com/a/./b/../c"),
        ("a missing slash after the scheme is added", "http:/example.com"),
        ("a percent-encoded host is decoded", "http://%41.com"),
        ("the Gemini preset", "https://generativelanguage.googleapis.com/v1beta/openai/"),
        ("longer than 2083 characters", f"http://{LONG_HOST}.com/"),
        ("percent-encoded credentials are kept", "http://user:p%40ss@host/"),
        ("non-ASCII credentials are escaped", "http://ÜSER:pä@bücher.example/"),
        ("the path, query and fragment are escaped", "http://example.com/a%2Fb/%7Euser/ü?q=ü #ü"),
        ("an invalid escape in the path is kept", "http://example.com/%zz"),
        ("a symbol host becomes punycode", "http://\u2603.net/"),
        ("a Japanese host becomes punycode", "http://\u4f8b\u3048.\u30c6\u30b9\u30c8/"),
        ("a leading hyphen in the host", "http://-x.com/"),
        ("an empty host label", "http://a..b/"),
        ("an empty port", "http://example.com:/"),
        ("a port with leading zeros", "http://example.com:0080/"),
        ("an upper-case https URL with its default port", "HTTPS://EXAMPLE.COM:443"),
        ("an IPv4-mapped IPv6 host", "http://[::ffff:192.168.1.1]/"),
        ("backslashes as slashes", "http:\\\\example.com\\path\\"),
        ("a backslash in the path", "http://example.com/a\\b"),
        ("an empty query", "http://example.com/?"),
        ("an empty fragment", "http://example.com/#"),
        ("a query ending in a slash", "http://example.com/??/"),
        ("a percent-encoded letter in the host", "http://EX%41MPLE.com/"),
        ("a non-ASCII path", "http://example.com/ä/"),
        ("the host 0", "http://0/"),
        ("the unspecified IPv6 host and the last port", "http://[::]:65535/"),
        ("encoded dot segments", "http://example.com/%2e%2E/x"),
        ("a soft hyphen in the host is dropped", "http://ab\u00adc.com/"),
        ("a zero-width space in the host is dropped", "http://a\u200bb.com/"),
        ("full-width letters in the host", "http://\uff21\uff22\uff23.com/"),
        ("a trailing dot on the host", "http://a.com./"),
        ("tabs and line breaks around the URL", "\thttp://x.com/\r\n"),
    ]
    refused = [
        ("not a URL", "not a url"),
        ("a host and port without a scheme", "localhost:11434"),
        ("an ftp URL", "ftp://x"),
        ("a file URL", "file:///etc/passwd"),
        ("a mailto URL", "mailto:x@y"),
        ("an empty URL", ""),
        ("a URL of spaces only", "   "),
        ("a scheme without a host", "http://"),
        ("credentials without a host", "http://user@"),
        ("a scheme-relative URL", "//example.com"),
        ("a port out of range", "http://localhost:99999"),
        ("an unclosed IPv6 host", "http://[::1"),
        ("an IPv4 part over 255", "http://256.1.1.1/"),
        ("a space in the host", "http://exa mple.com"),
        ("an invalid escape in the host", "http://exa%mple.com/"),
        ("an empty punycode label", "http://xn--/"),
        ("an invalid punycode label", "http://xn--zz.com/"),
        ("text after an IPv6 host", "http://[::1]x/"),
        ("five IPv4 parts", "http://1.2.3.4.5/"),
        ("credentials and a port without a host", "https://user@:443/"),
        ("an IPv4 number over 32 bits", "http://0x100000000/"),
        ("an integer", 11434),
        ("null", None),
        ("an object", {"url": "http://x"}),
        ("a list", ["http://x"]),
    ]
    return [
        (f"base_url: {name}", {**required, "base_url": url}) for name, url in accepted + refused
    ]


def _api_key_cases(required: dict[str, Any]) -> list[Case]:
    """`api_key` as `ApiKey` reads it: stripped with Python's `str.strip`, at most 500
    characters, printable ASCII only; `None` keeps the saved key and `""` removes it."""
    keys: list[Case] = [
        ("null", None),
        ("surrounding spaces are stripped", "  sk-x  "),
        ("empty removes the key", ""),
        ("spaces only remove the key", "   "),
        ("a no-break and an ideographic space are stripped", "\u00a0sk-x\u3000"),
        ("information separators are stripped (Python's str.strip)", "\x1fsk-x\x1c"),
        ("a trailing newline is stripped", "sk-x\n"),
        ("500 characters inside spaces", "  " + "k" * 500 + "  "),
        ("every printable ASCII character", "".join(chr(c) for c in range(0x21, 0x7F))),
        ("an inner space", "sk x"),
        ("an inner tab", "sk\tx"),
        ("a non-ASCII letter", "sk-é"),
        ("a zero-width space", "sk-\u200bx"),
        ("a curly quote", "\u201csk-x\u201d"),
        ("501 characters", "k" * 501),
        (
            "501 characters with an inner space: only the length is reported",
            "k" * 250 + " " + "k" * 250,
        ),
        ("exactly 500 characters", "k" * 500),
        ("501 characters after stripping", "  " + "k" * 501 + "  "),
        ("501 accented letters: the length is reported, not the letters", "é" * 501),
        ("600 characters (the count is in the message)", "k" * 600),
        ("a next-line and a line separator are stripped", "\x85sk-x\u2028"),
        ("a vertical tab and a form feed are stripped", "\x0bsk-x\x0c"),
        ("a byte-order mark is not stripped", "\ufeffsk-x"),
        ("an integer", 12345),
        ("a list", ["sk-x"]),
        ("an object", {"key": "sk-x"}),
        ("a boolean", True),
    ]
    return [(f"api_key: {name}", {**required, "api_key": key}) for name, key in keys]


def _name_cases(required: dict[str, Any]) -> list[Case]:
    """`name` as `ProviderName` reads it: pydantic-core's strip, then 1 to 60 characters."""
    names: list[Case] = [
        ("surrounding spaces are stripped", "  My OpenAI  "),
        ("no-break and em spaces are stripped", "\u00a0Local\u2003"),
        ("an information separator is kept (pydantic-core's strip)", "\x1fname"),
        ("60 characters", "n" * 60),
        ("60 characters inside spaces", " " + "n" * 60 + " "),
        ("60 accented characters (characters, not bytes)", "é" * 60),
        ("60 emoji (code points, not UTF-16 units)", "\U0001f600" * 60),
        ("empty", ""),
        ("spaces only", "   "),
        ("61 characters", "n" * 61),
        ("61 accented characters", "é" * 61),
        ("an integer", 5),
        ("null", None),
        ("a boolean", True),
        ("an object", {"text": "n"}),
        ("a list", ["n"]),
        ("a float", 1.0),
        ("60 code points of letters and combining accents", "e\u0301" * 30),
        ("62 code points of letters and combining accents", "e\u0301" * 31),
        (
            "8 family emoji (56 code points)",
            "\U0001f469\u200d\U0001f469\u200d\U0001f467\u200d\U0001f466" * 8,
        ),
        (
            "9 family emoji (63 code points)",
            "\U0001f469\u200d\U0001f469\u200d\U0001f467\u200d\U0001f466" * 9,
        ),
        ("30 flags (60 code points)", "\U0001f1ea\U0001f1f8" * 30),
        ("31 flags (62 code points)", "\U0001f1ea\U0001f1f8" * 31),
        ("a next-line and a line separator are stripped", "\x85name\u2028"),
        ("a byte-order mark is kept", "\ufeffname"),
    ]
    return [(f"name: {name}", {**required, "name": value}) for name, value in names]


def _kind_cases(required: dict[str, Any]) -> list[Case]:
    kinds: list[Case] = [
        ("every preset: ollama", "ollama"),
        ("every preset: ollama_cloud", "ollama_cloud"),
        ("every preset: openai", "openai"),
        ("every preset: anthropic", "anthropic"),
        ("every preset: gemini", "gemini"),
        ("every preset: openai_compatible", "openai_compatible"),
        ("every preset: anthropic_compatible", "anthropic_compatible"),
        ("wrong case", "OpenAI"),
        ("unknown", "mistral"),
        ("null", None),
        ("an integer", 1),
        ("a list", ["openai"]),
        ("an object", {"kind": "openai"}),
    ]
    return [(f"kind: {name}", {**required, "kind": kind}) for name, kind in kinds]


def _provider_id_cases(required: dict[str, Any]) -> list[Case]:
    """`provider_id` as `ProviderId` reads it: 1 to 40 of `[A-Za-z0-9_-]`."""
    ids: list[Case] = [
        ("the environment's", "environment"),
        ("a uuid4 hex", "0f8fad5bd9cb469fa16570867728950e"),
        ("dashes and underscores", "my_provider-2"),
        ("40 characters", "p" * 40),
        ("empty (the singular message)", ""),
        ("41 characters (the plural message)", "p" * 41),
        ("a slash", "a/b"),
        ("a space", "ab cd"),
        ("an accented letter", "é"),
        ("an integer", 5),
        ("null", None),
        ("a list", ["environment"]),
        ("an object", {}),
        ("40 characters with a space (the pattern)", "p" * 20 + " " + "p" * 19),
        ("41 characters with a space (the length, not the pattern)", "p" * 20 + " " + "p" * 20),
    ]
    return [(f"provider_id: {name}", {**required, "provider_id": value}) for name, value in ids]


def _model_cases(required: dict[str, Any]) -> list[Case]:
    """`model` as `ModelName` reads it: 1 to 200 characters without whitespace."""
    models: list[Case] = [
        ("an Ollama tag", "llama3.2:3b"),
        ("a slash", "models/gemini-2.0-flash"),
        ("non-ASCII", "\u540d\u524d"),
        ("200 characters", "m" * 200),
        ("a space (pattern)", "gpt 4o"),
        ("a tab (pattern)", "gpt\t4o"),
        ("a no-break space (Unicode whitespace, pattern)", "gpt\u00a04o"),
        ("a trailing space is not stripped (pattern)", "gpt-4o "),
        ("empty (the singular message, not the pattern)", ""),
        ("201 characters", "m" * 201),
        ("a float", 4.5),
        ("null", None),
        ("a list", ["gpt-4o"]),
        ("an object", {"name": "gpt-4o"}),
        ("200 code points of letters and combining accents", "e\u0301" * 100),
        ("202 code points of letters and combining accents", "e\u0301" * 101),
        ("210 characters with spaces (the length, not the pattern)", "a b" * 70),
        ("a zero-width space is not whitespace", "gpt\u200b4o"),
        ("a line separator (pattern)", "gpt\u20284o"),
    ]
    return [(f"model: {name}", {**required, "model": value}) for name, value in models]


def learner_profile() -> list[Case]:
    valid = {"level": "B1", "explanations": "english"}
    return [
        ("valid", valid),
        ("valid: native explanations", {"level": "C2", "explanations": "native"}),
        *[
            (f"valid: level {level}", {"level": level, "explanations": "native"})
            for level in ("A1", "A2", "B2", "C1")
        ],
        ("missing explanations", {"level": "B1"}),
        ("missing level", {"explanations": "english"}),
        ("an empty object", {}),
        ("an extra field", {**valid, "native_language": "es"}),
        ("two extra fields, reported in input order", {"zeta": 1, **valid, "alpha": 2}),
        ("a lowercase level", {**valid, "level": "b1"}),
        ("an unknown level", {**valid, "level": "D1"}),
        ("an unknown explanation language", {**valid, "explanations": "spanish"}),
        ("null for a level", {**valid, "level": None}),
        ("an integer for a level", {**valid, "level": 1}),
        ("a list for explanations", {**valid, "explanations": ["english"]}),
        ("only an extra field", {"source": "saved"}),
        ("an object for a level", {**valid, "level": {"code": "B1"}}),
        ("a list for a level", {**valid, "level": ["B1"]}),
        ("a boolean for explanations", {**valid, "explanations": True}),
        (
            "a wrong level and an extra key in another case",
            {"level": "b1", "LEVEL": "B1", "explanations": "english"},
        ),
        ("several at once", {"level": "Z9", "explanations": "french", "source": "saved"}),
        *NOT_OBJECTS,
    ]


def provider_create() -> list[Case]:
    required = {"name": "Ollama", "kind": "ollama", "base_url": "http://localhost:11434/"}
    return [
        ("valid without a key", required),
        (
            "valid with a key, name and key stripped",
            {
                "name": "  My OpenAI  ",
                "kind": "openai",
                "base_url": "https://api.openai.com/v1",
                "api_key": "  sk-x  ",
            },
        ),
        *_name_cases(required),
        *_kind_cases(required),
        *_url_cases(required),
        *_api_key_cases(required),
        ("an empty object", {}),
        ("missing base_url", {"name": "Ollama", "kind": "ollama"}),
        ("missing name and kind", {"base_url": "http://localhost:11434"}),
        ("an extra field", {**required, "id": "abc"}),
        ("two extra fields, reported in input order", {"zz": 1, **required, "aa": 2}),
        (
            "several at once",
            {
                "zz": 1,
                "name": "",
                "kind": "nope",
                "base_url": "ftp://x",
                "api_key": "a b",
                "extra": 1,
            },
        ),
        (
            "several at once with missing fields",
            {"api_key": 5, "base_url": "not a url", "from_environment": False},
        ),
        *NOT_OBJECTS,
    ]


def provider_update() -> list[Case]:
    required = {"name": "Work", "base_url": "https://api.openai.com/v1/"}
    return [
        ("valid without a key", required),
        ("valid with a new key", {**required, "api_key": " sk-new "}),
        ("valid: an empty key removes it", {**required, "api_key": ""}),
        *_name_cases(required),
        *_url_cases(required),
        *_api_key_cases(required),
        ("an empty object", {}),
        ("missing name", {"base_url": "http://localhost:11434"}),
        ("missing base_url", {"name": "Work"}),
        ("a kind (the preset never changes)", {**required, "kind": "openai"}),
        (
            "several at once",
            {"name": "n" * 61, "base_url": "", "api_key": "k" * 501, "kind": "openai"},
        ),
        *NOT_OBJECTS,
    ]


def provider_connection() -> list[Case]:
    required = {"kind": "openai_compatible", "base_url": "http://localhost:8080/v1/"}
    return [
        ("valid", required),
        (
            "valid with a key and a provider id",
            {**required, "api_key": "  sk-x  ", "provider_id": "abc123"},
        ),
        ("valid with explicit nulls", {**required, "api_key": None, "provider_id": None}),
        *_kind_cases(required),
        *_url_cases(required),
        *_api_key_cases(required),
        *_provider_id_cases(required),
        ("an empty object", {}),
        ("missing kind", {"base_url": "http://localhost:11434"}),
        ("an extra field", {**required, "name": "Local"}),
        (
            "several at once",
            {"kind": "custom", "base_url": "localhost:8080", "provider_id": "a b", "x": 1},
        ),
        *NOT_OBJECTS,
    ]


FLAGS_WITH_BOTH: list[Case] = [
    # True gives the model check's "takes no provider_id or model", False is accepted, and
    # anything else is a field error. A float with no fraction inside the i64 range reads as an
    # integer (so `bool_parsing` unless 0 or 1); an integer outside that range is `bool_type`.
    ("the string 1", "1"),
    ("the string 0", "0"),
    ("the string Yes", "Yes"),
    ("the string NO", "NO"),
    ("the string oN", "oN"),
    ("the string 1.0", "1.0"),
    ("a dotless i", "\u0131"),
    ("the float 0.0", 0.0),
    ("the float -0.0", -0.0),
    ("the float 1.0", 1.0),
    ("the float 0.5", 0.5),
    ("the float 2.0", 2.0),
    ("the float -2.0", -2.0),
    ("the float 1e18", 1e18),
    ("the float 9.2e18", 9.2e18),
    ("the float 9.3e18 (past i64)", 9.3e18),
    ("the float -9.3e18 (past i64)", -9.3e18),
    ("the float 1e300", 1e300),
    ("the float 2.5e-300", 2.5e-300),
    ("the integer -1", -1),
    ("the integer 3", 3),
    ("the largest i64", 9223372036854775807),
    ("the smallest i64", -9223372036854775808),
    ("one past the largest i64", 9223372036854775808),
    ("the largest u64", 18446744073709551615),
    ("one past the largest u64", 18446744073709551616),
    ("an object", {"value": True}),
]


def task_input() -> list[Case]:
    both = {"provider_id": "environment", "model": "llama3.2:3b"}
    flags: list[Case] = [
        ("the string true", "true"),
        ("the string TRUE", "TRUE"),
        ("the string On", "On"),
        ("the string yes", "yes"),
        ("the string t", "t"),
        ("the integer 1", 1),
        ("the float 1.0", 1.0),
        ("the integer 2", 2),
        ("the float 1.5", 1.5),
        ("the string maybe", "maybe"),
        ("an empty string", ""),
        ("a padded string", " true"),
        ("null", None),
        ("a list", [True]),
    ]
    return [
        ("valid: a provider and a model", both),
        (
            "valid: a provider and a model, explicitly not following",
            {**both, "same_as_conversation": False},
        ),
        ("valid: following the conversation", {"same_as_conversation": True}),
        (
            "valid: following the conversation with explicit nulls",
            {"provider_id": None, "model": None, "same_as_conversation": True},
        ),
        *_provider_id_cases({"model": "gpt-4o"}),
        *_model_cases({"provider_id": "environment"}),
        *[
            (f"same_as_conversation: {name}", {"same_as_conversation": flag})
            for name, flag in flags
        ],
        ("lax false with both: the string off", {**both, "same_as_conversation": "off"}),
        ("lax false with both: the integer 0", {**both, "same_as_conversation": 0}),
        *[
            (f"with both, same_as_conversation: {name}", {**both, "same_as_conversation": flag})
            for name, flag in FLAGS_WITH_BOTH
        ],
        ("an empty object (neither form)", {}),
        ("only a provider", {"provider_id": "environment"}),
        ("only a model", {"model": "gpt-4o"}),
        ("explicit nulls without following", {"provider_id": None, "model": None}),
        ("both forms", {**both, "same_as_conversation": True}),
        ("following with a model", {"model": "gpt-4o", "same_as_conversation": True}),
        ("following with a provider", {"provider_id": "abc", "same_as_conversation": True}),
        ("a field error stops the model check", {"model": "a b"}),
        ("an extra field", {**both, "task": "notes"}),
        (
            "several at once",
            {"provider_id": "a b", "model": "", "same_as_conversation": "x", "extra": 1},
        ),
        *NOT_OBJECTS,
    ]


def task_test_request() -> list[Case]:
    required = {"provider_id": "environment", "model": "llama3.2:3b"}
    return [
        ("valid", required),
        *_provider_id_cases({"model": "gpt-4o"}),
        *_model_cases({"provider_id": "environment"}),
        ("an empty object", {}),
        ("missing model", {"provider_id": "environment"}),
        ("missing provider_id", {"model": "gpt-4o"}),
        ("nulls for both", {"provider_id": None, "model": None}),
        ("an extra field", {**required, "prompt": "hi"}),
        ("several at once", {"provider_id": 5, "model": 5.5, "same_as_conversation": True}),
        *NOT_OBJECTS,
    ]


BODIES: dict[str, tuple[type[BaseModel], list[Case]]] = {
    "LearnerProfile": (LearnerProfile, learner_profile()),
    "ProviderCreate": (ProviderCreate, provider_create()),
    "ProviderUpdate": (ProviderUpdate, provider_update()),
    "ProviderConnection": (ProviderConnection, provider_connection()),
    "TaskInput": (TaskInput, task_input()),
    "TaskTestRequest": (TaskTestRequest, task_test_request()),
}


def record(model: type[BaseModel], name: str, value: Any) -> dict[str, Any]:
    # A round trip through JSON text: the api reads `json.loads` of the request.
    body = json.loads(json.dumps(value))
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


def main() -> None:
    golden: dict[str, list[dict[str, Any]]] = {}
    for body, (model, cases) in BODIES.items():
        names = [name for name, _ in cases]
        duplicates = sorted({name for name in names if names.count(name) > 1})
        assert not duplicates, f"{body}: duplicate case names {duplicates}"
        golden[body] = [record(model, name, value) for name, value in cases]
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    for body, cases_out in golden.items():
        refused = sum("errors" in case for case in cases_out)
        print(f"{body}: {len(cases_out)} cases ({len(cases_out) - refused} ok, {refused} refused)")


if __name__ == "__main__":
    main()
