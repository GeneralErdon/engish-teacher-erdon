"""Record `sealed.json`: how the Python api seals secret columns and reads the master key, for
`services/api/tests/secret_box.rs` and `services/api/tests/secret_key.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_sealed.py

The sections (bytes in hex, in the fields ending in `_hex`; the masters are structured, not
random, and the fields avoid credential-like names, so gitleaks has nothing to flag):
- `derived`: `derive_key(master, purpose)` for a few masters and purposes.
- `sealed`: `SecretBox(derive_key(master, "columns")).seal(plaintext, context)`. Sealing takes a
  random nonce: here `os.urandom` hands out the nonces of a fixed sequence instead, so every run
  writes the same file, and each value is checked to hold its nonce.
- `refused`: values that do not open, with the master and the purpose of the box that tries, and
  what Python raises: `SecretBoxError`'s message, or `UnicodeDecodeError` for a plaintext that
  is not UTF-8 (Python crashes there; Rust says it cannot open).
- `master_keys`: texts given as `VT_SECRET_KEY`, stored in the keyring, and written (UTF-8) to
  the key file, with what `load_master_key` makes of each: the source and the key's value, or
  the exception. `ValueError` (in the environment or the keyring) and `UnicodeDecodeError` (in
  the file) are Python crashing on text that is not ASCII; Rust reports a malformed key instead.
  The environment and the file are read with an empty keyring at hand, which must stay unused
  (but for an empty environment, which counts as unset: the keyring makes a new key).
- `key_files`: raw bytes written to the key file, with the same outcomes.

With `--open`, it reads `[{"master_hex", "plaintext", "context", "sealed_hex"}]` on stdin:
values the Rust api sealed. Python must open each one with the same context
(`cargo test -p vt-api --test secret_box -- --ignored` sends them).
"""

import base64
import hashlib
import json
import os
import sys
import tempfile
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from unittest import mock

from cryptography.hazmat.primitives.ciphers.aead import AESGCM

from vt_api.adapters.secret_box import SecretBox, SecretBoxError, derive_key
from vt_api.adapters.secret_key import (
    KEYRING_SERVICE,
    KEYRING_USERNAME,
    MasterKey,
    SecretKeyError,
    load_master_key,
)

OUTPUT = Path(__file__).with_name("sealed.json")

MASTERS = {
    "counting": bytes(range(32)),
    "zeros": bytes(32),
    "ones": b"\xff" * 32,
    "text": b"voice-tutor/test-master-key/32b!",
}
PURPOSES = ["columns", "sqlcipher", "", "Columns", "columns ", "clé 🔑", "purpose/" * 40]

OPENAI = "llm_providers.api_key|openai|https://api.openai.com/v1"
ANTHROPIC = "llm_providers.api_key|anthropic|https://api.anthropic.com"
ACCENTED = "llm_providers.api_key|ollama_cloud|https://ollama.com/ñandú/🔑"
LONG_ASCII = "sk-ant-api03-" + "".join(chr(0x20 + i % 95) for i in range(4000))
LONG_MULTIBYTE = "clé 🔑 ñ ß 👩‍💻 " * 300

# (name, master, plaintext, context)
SEALED: list[tuple[str, str, str, str]] = [
    ("the Python test's key and row", "counting", "sk-fake-1234", "row 1"),
    ("an OpenAI key bound to its row", "counting", "sk-proj-fake-1234567890", OPENAI),
    ("an empty plaintext", "counting", "", OPENAI),
    ("an empty context", "counting", "sk-fake-1234", ""),
    ("an empty plaintext and context", "counting", "", ""),
    ("one AES block", "counting", "k" * 16, "row 1"),
    ("one byte past an AES block", "counting", "k" * 17, "row 1"),
    ("accents", "counting", "clé secrète àéîõü ñ ç ß", ANTHROPIC),
    ("emoji, with a joiner and a variation selector", "counting", "🔑 key 🗝️ 👩‍💻", OPENAI),
    ("control characters", "counting", "line 1\nline 2\ttab\0nul\r\n", "row 1"),
    ("a long ASCII key", "counting", LONG_ASCII, OPENAI),
    ("a long multi-byte text and context", "counting", LONG_MULTIBYTE, ACCENTED * 20),
    ("a context with accents and emoji", "counting", "sk-fake-1234", ACCENTED),
    ("the zeros master", "zeros", "sk-fake-1234", OPENAI),
    ("the ones master", "ones", "sk-fake-1234", OPENAI),
    ("the text master", "text", "sk-ant-api03-fake", ANTHROPIC),
]

# The value most refused cases start from.
BASE_CASE = "an OpenAI key bound to its row"
EMPTY_CASE = "an empty plaintext"
NOT_SEALED = "not a sealed value"
CANNOT_OPEN = "wrong key or context, or damaged data"


class Nonces:
    """`os.urandom` for `SecretBox.seal`: the nonces of a fixed sequence."""

    def __init__(self) -> None:
        self.count = 0
        self.last = b""

    def __call__(self, size: int) -> bytes:
        assert size == 12, f"a {size}-byte nonce"
        self.count += 1
        self.last = hashlib.sha256(f"sealed.json nonce {self.count}".encode()).digest()[:size]
        return self.last


def _seal(nonces: Nonces, master: bytes, plaintext: str, context: str) -> bytes:
    with mock.patch.object(os, "urandom", nonces):
        sealed = SecretBox(derive_key(master, "columns")).seal(plaintext, context)
    assert sealed[1:13] == nonces.last, "the nonce is not where the layout says"
    assert len(sealed) == 1 + 12 + len(plaintext.encode()) + 16
    return sealed


def _flip(sealed: bytes, index: int, bit: int = 1) -> bytes:
    changed = bytearray(sealed)
    changed[index] ^= bit
    return bytes(changed)


def _sealed_raw(master: bytes, nonce: bytes, plaintext: bytes, context: str) -> bytes:
    """The layout around any plaintext bytes, which `seal` (taking a `str`) cannot make."""
    return (
        b"\x01"
        + nonce
        + AESGCM(derive_key(master, "columns")).encrypt(nonce, plaintext, context.encode())
    )


def _refused(sealed: dict[str, bytes]) -> list[dict[str, str]]:
    base, empty = sealed[BASE_CASE], sealed[EMPTY_CASE]
    other = sealed["the Python test's key and row"]
    counting = MASTERS["counting"]
    nonce, other_nonce = (hashlib.sha256(f"raw nonce {n}".encode()).digest()[:12] for n in (1, 2))
    # (name, master, purpose, context, value)
    cases: list[tuple[str, str, str, str, bytes]] = [
        ("another provider", "counting", "columns", OPENAI.replace("openai", "anthropic"), base),
        ("another URL: a trailing slash", "counting", "columns", OPENAI + "/", base),
        ("another host", "counting", "columns", OPENAI.replace("openai.com", "evil.test"), base),
        ("the context in capitals", "counting", "columns", OPENAI.upper(), base),
        ("an empty context", "counting", "columns", "", base),
        ("the context and a NUL", "counting", "columns", OPENAI + "\0", base),
        ("another master", "zeros", "columns", OPENAI, base),
        ("another purpose", "counting", "sqlcipher", OPENAI, base),
        ("version 0", "counting", "columns", OPENAI, b"\x00" + base[1:]),
        ("version 2", "counting", "columns", OPENAI, b"\x02" + base[1:]),
        ("version 255", "counting", "columns", OPENAI, b"\xff" + base[1:]),
        ("the nonce's first byte flipped", "counting", "columns", OPENAI, _flip(base, 1)),
        ("the nonce's last byte flipped", "counting", "columns", OPENAI, _flip(base, 12, 0x80)),
        ("the ciphertext's first byte flipped", "counting", "columns", OPENAI, _flip(base, 13)),
        ("the tag's first byte flipped", "counting", "columns", OPENAI, _flip(base, -16)),
        ("the last byte flipped", "counting", "columns", OPENAI, _flip(base, -1)),
        ("the last byte dropped", "counting", "columns", OPENAI, base[:-1]),
        ("the tag dropped", "counting", "columns", OPENAI, base[:-16]),
        ("cut to 29 bytes", "counting", "columns", OPENAI, base[:29]),
        ("cut to 28 bytes", "counting", "columns", OPENAI, base[:28]),
        ("cut to 20 bytes", "counting", "columns", OPENAI, base[:20]),
        ("cut to 13 bytes", "counting", "columns", OPENAI, base[:13]),
        ("only the version", "counting", "columns", OPENAI, base[:1]),
        ("empty", "counting", "columns", OPENAI, b""),
        ("a byte appended", "counting", "columns", OPENAI, base + b"\x00"),
        ("an empty plaintext's value without its last byte", "counting", "columns", OPENAI,
         empty[:-1]),
        ("the version and 28 zeros", "counting", "columns", OPENAI, b"\x01" + bytes(28)),
        ("another value's nonce", "counting", "columns", OPENAI,
         base[:1] + other[1:13] + base[13:]),
        ("a plaintext that is not UTF-8", "counting", "columns", OPENAI,
         _sealed_raw(counting, nonce, b"\xff\xfesk-fake", OPENAI)),
        ("a lone surrogate (CESU-8)", "counting", "columns", OPENAI,
         _sealed_raw(counting, other_nonce, "sk-\ud800".encode("utf-8", "surrogatepass"), OPENAI)),
    ]  # fmt: skip
    refused = []
    for name, master, purpose, context, value in cases:
        box = SecretBox(derive_key(MASTERS[master], purpose))
        try:
            opened = box.open(value, context)
        except SecretBoxError as error:
            outcome = str(error)
        except UnicodeDecodeError:
            outcome = "UnicodeDecodeError"
        else:
            raise AssertionError(f"{name}: opened as {opened!r}")
        refused.append(
            {
                "name": name,
                "master_hex": MASTERS[master].hex(),
                "purpose": purpose,
                "context": context,
                "sealed_hex": value.hex(),
                "error": outcome,
            }
        )
    return refused


# ---------------------------------------------------------------- the master key

KEY = bytes(range(32))
ENCODED = base64.b64encode(KEY).decode()
# A key whose base64 holds both `+` and `/`.
PLUS_SLASH = bytes([0xFB, 0xEF, 0xBE, 0xFF, 0xFF, 0xFF] * 5 + [0xFB, 0xEF])
PLUS_SLASH_ENCODED = base64.b64encode(PLUS_SLASH).decode()
assert "+" in PLUS_SLASH_ENCODED
assert "/" in PLUS_SLASH_ENCODED
# The last character before `=` carries 4 bits of the key and 2 that must be 0: set them.
assert ENCODED.endswith("8=")
NON_CANONICAL = ENCODED[:-2] + "9="

# (name, text)
MASTER_KEYS: list[tuple[str, str]] = [
    ("canonical", ENCODED),
    ("with + and /", PLUS_SLASH_ENCODED),
    ("spaces around", f"  {ENCODED}  "),
    ("a trailing newline, as a key file has", ENCODED + "\n"),
    ("a Windows line ending", ENCODED + "\r\n"),
    ("tabs and newlines around", f"\t\n {ENCODED} \n\t"),
    ("a vertical tab and a form feed around", f"\x0b{ENCODED}\x0c"),
    ("a carriage return alone after", ENCODED + "\r"),
    ("information separators around (whitespace to str.strip)", f"\x1c\x1d{ENCODED}\x1e\x1f"),
    ("a no-break space around", f"\N{NO-BREAK SPACE}{ENCODED}\N{NO-BREAK SPACE}"),
    ("an ideographic space before", f"\N{IDEOGRAPHIC SPACE}{ENCODED}"),
    ("a next-line character after", f"{ENCODED}\x85"),
    ("a zero-width space before (not whitespace)", f"\N{ZERO WIDTH SPACE}{ENCODED}"),
    ("a NUL after", ENCODED + "\0"),
    ("missing padding", ENCODED.rstrip("=")),
    ("extra padding", ENCODED + "="),
    ("three padding characters", ENCODED + "=="),
    ("padding inside", ENCODED[:8] + "=" + ENCODED[8:-1]),
    ("data after the padding", ENCODED + "AAAA"),
    ("a space inside", ENCODED[:20] + " " + ENCODED[20:]),
    ("a newline inside", ENCODED[:20] + "\n" + ENCODED[20:]),
    ("a character outside the alphabet", ENCODED[:-2] + "!="),
    ("an accented letter inside", ENCODED[:20] + "é" + ENCODED[21:]),
    ("quoted, as in a .env file", f'"{ENCODED}"'),
    ("the URL-safe alphabet", PLUS_SLASH_ENCODED.replace("+", "-").replace("/", "_")),
    ("non-canonical trailing bits", NON_CANONICAL),
    ("in lower case: another valid key", ENCODED.lower()),
    ("31 bytes", base64.b64encode(KEY[:31]).decode()),
    ("33 bytes", base64.b64encode(KEY + b"\x20").decode()),
    ("the key in hex", KEY.hex()),
    ("empty", ""),
    ("only spaces", "   "),
    ("only a newline", "\n"),
    ("only padding", "=="),
]

# (name, bytes): key files that are not ASCII text.
KEY_FILES: list[tuple[str, bytes]] = [
    ("a UTF-8 byte order mark", b"\xef\xbb\xbf" + ENCODED.encode() + b"\n"),
    ("UTF-16", (ENCODED + "\n").encode("utf-16")),
    ("a Latin-1 byte", b"\xe9" + ENCODED.encode()),
    ("bytes that are not UTF-8", b"\xff\xfe\xfd"),
    ("a high byte after the key", ENCODED.encode() + b"\n\x80"),
]


@dataclass
class MemoryKeyring:
    entries: dict[tuple[str, str], str] = field(default_factory=dict)

    def get_password(self, service: str, username: str) -> str | None:
        return self.entries.get((service, username))

    def set_password(self, service: str, username: str, password: str) -> None:
        self.entries[service, username] = password


def _outcome(load: Callable[[], MasterKey], recorded_key: bool) -> dict[str, Any]:
    try:
        key = load()
    except (SecretKeyError, ValueError) as error:
        return {"error": type(error).__name__}
    outcome: dict[str, Any] = {"source": key.source}
    if recorded_key:
        outcome["value_hex"] = key.value.hex()
    return outcome


def _master_key_outcomes(text: str) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as folder:
        absent = Path(folder) / "absent" / "secret.key"

        keyring = MemoryKeyring()
        environment = _outcome(
            lambda: load_master_key(environment=text, key_file=absent, keyring=keyring),
            recorded_key=bool(text),  # an empty value is unset: the keyring makes a new key
        )
        assert not absent.parent.exists()
        assert (keyring.entries == {}) == bool(text), keyring

        stored = {(KEYRING_SERVICE, KEYRING_USERNAME): text}
        keyring = MemoryKeyring(dict(stored))
        from_keyring = _outcome(
            lambda: load_master_key(environment=None, key_file=absent, keyring=keyring),
            recorded_key=True,
        )
        assert keyring.entries == stored, "a stored value is never replaced"
        assert not absent.parent.exists()

    return {
        "environment": environment,
        "keyring": from_keyring,
        "file": _file_outcome(text.encode()),
    }


def _file_outcome(content: bytes) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "secret.key"
        path.write_bytes(content)
        keyring = MemoryKeyring()
        outcome = _outcome(
            lambda: load_master_key(environment=None, key_file=path, keyring=keyring),
            recorded_key=True,
        )
        assert keyring.entries == {}
        assert path.read_bytes() == content, "a key file is never replaced"
    return outcome


def _unique(names: list[str], section: str) -> None:
    duplicates = sorted({name for name in names if names.count(name) > 1})
    assert not duplicates, f"{section}: duplicate case names {duplicates}"


def record() -> None:
    derived = [
        {
            "master_hex": master.hex(),
            "purpose": purpose,
            "derived_hex": derive_key(master, purpose).hex(),
        }
        for master in MASTERS.values()
        for purpose in PURPOSES
    ]
    nonces = Nonces()
    values = {
        name: _seal(nonces, MASTERS[master], plaintext, context)
        for name, master, plaintext, context in SEALED
    }
    sealed = [
        {
            "name": name,
            "master_hex": MASTERS[master].hex(),
            "plaintext": plaintext,
            "context": context,
            "sealed_hex": values[name].hex(),
        }
        for name, master, plaintext, context in SEALED
    ]
    refused = _refused(values)
    master_keys = [
        {"name": name, "text": text} | _master_key_outcomes(text) for name, text in MASTER_KEYS
    ]
    key_files = [
        {"name": name, "bytes_hex": content.hex(), "file": _file_outcome(content)}
        for name, content in KEY_FILES
    ]
    _unique([name for name, *_ in SEALED], "sealed")
    _unique([case["name"] for case in refused], "refused")
    _unique([name for name, _ in MASTER_KEYS], "master_keys")
    _unique([name for name, _ in KEY_FILES], "key_files")

    golden = {
        "derived": derived,
        "sealed": sealed,
        "refused": refused,
        "master_keys": master_keys,
        "key_files": key_files,
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        f"{len(derived)} derived keys, {len(sealed)} sealed, {len(refused)} refused, "
        f"{len(master_keys)} master keys, {len(key_files)} key files"
    )


def open_rust_values() -> None:
    values: list[dict[str, str]] = json.load(sys.stdin)
    assert values, "no values on stdin"
    for value in values:
        box = SecretBox(derive_key(bytes.fromhex(value["master_hex"]), "columns"))
        opened = box.open(bytes.fromhex(value["sealed_hex"]), value["context"])
        assert opened == value["plaintext"], f"{value['plaintext']!r} opened as {opened!r}"
    print(f"Python opened the {len(values)} values sealed in Rust")


if __name__ == "__main__":
    if sys.argv[1:] == ["--open"]:
        open_rust_values()
    else:
        assert not sys.argv[1:], "usage: record_sealed.py [--open]"
        record()
