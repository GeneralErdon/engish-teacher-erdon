"""Record `config.json`: how the Python api's `Settings` (pydantic-settings) reads the `VT_*`
variables, for `services/api/tests/config.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_config.py

Every inherited `VT_*` variable (in any letter case) is removed first, then each case sets only
the variables it names and builds `Settings`: `Settings(_env_file=None)`, or with a `.env` file
written from the case's `dotenv` text into a temporary folder.

The sections:
- `defaults`: the settings with nothing set.
- `accepted`: an environment and the settings it gives.
- `refused`: an environment and the problems pydantic reports, in its order (the fields'), each as
  the variable (`VT_` plus the field name in capitals) and pydantic's message. A problem with an
  item of `VT_CORS_ORIGINS` (pydantic's `loc` `("cors_origins", 1)`) names the variable.
- `edges`: an environment with whichever pydantic gives, `settings` or `problems`: the spellings
  of numbers, URLs, paths and patterns at the edge of what pydantic accepts.
- `booleans`: each spelling given to both `VT_KEYRING` and `VT_KEEP_AUDIO`, with the value both
  take or the problems.
- `dotenv`: an environment and a `.env` file's text, with `settings` or `problems`. Names a case
  needs from the environment for `${NAME}` start with `VOICE_TUTOR_TEST_`.
- `directory_problems`: the message for a `DirectoryPath` (`VT_UI_DIR`, `VT_LOCAL_ENGINES_DIR`)
  that does not exist, and for one that is a file. The paths are temporary, so only the
  messages are kept.

The settings are written field by field in the model's order: strings, integers, booleans and
`null` as they are; floats as `repr` (so `0.95` stays exact); URLs and paths as `str`; secrets as
their value; the origins as a list.
"""

import json
import os
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

from pydantic import HttpUrl, SecretStr, ValidationError

from vt_api.config import Settings

OUTPUT = Path(__file__).with_name("config.json")
ENV_EXAMPLE = Path(__file__).parents[4] / ".env.example"

type Environment = dict[str, str]
type Case = tuple[str, Environment]
type DotenvCase = tuple[str, Environment, str]

ACCEPTED: list[Case] = [
    (
        "every variable set (but the two folders that must exist)",
        {
            "VT_PROFILE": "nvidia",
            "VT_HOST": "0.0.0.0",  # noqa: S104 - a value to read, nothing binds to it
            "VT_PORT": "9000",
            "VT_CORS_ORIGINS": '["http://a.example","http://b.example:5173"]',
            "VT_LOG_LEVEL": "DEBUG",
            "VT_LLM_PROVIDER": "anthropic",
            "VT_LLM_BASE_URL": "https://api.anthropic.com",
            "VT_LLM_MODEL": "some-model",
            "VT_LLM_API_KEY": "sk-test-1234",
            "VT_LLM_TEMPERATURE": "1.2",
            "VT_STT_BACKEND": "whispercpp",
            "VT_STT_BASE_URL": "http://localhost:8000/v1",
            "VT_STT_MODEL": "Systran/faster-whisper-large-v3-turbo",
            "VT_STT_GPU_BASE_URL": "http://localhost:8002/v1",
            "VT_STT_GPU_MODELS_ROOT": "/srv/models",
            "VT_STT_GPU_MODEL": "ggerganov/whisper.cpp/ggml-base.en.bin",
            "VT_TTS_BASE_URL": "http://localhost:8880/v1",
            "VT_TTS_MODEL": "kokoro",
            "VT_TTS_VOICE": "bf_emma",
            "VT_TTS_SPEED": "1.1",
            "VT_MAX_TURN_S": "300",
            "VT_SPEECH_MODELS_DIR": "data/models",
            "VT_PRON_BASE_URL": "http://localhost:8001",
            "VT_LEARNER_L1": "fra",
            "VT_LEARNER_LEVEL": "C2",
            "VT_LEARNER_EXPLANATIONS": "english",
            "VT_NOTES_DIR": "data/notes",
            "VT_DATABASE_URL": "sqlite:///data/voice-tutor.db",
            "VT_SECRET_KEY": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "VT_SECRET_KEY_FILE": "data/secret.key",
            "VT_KEYRING": "false",
            "VT_KEEP_AUDIO": "true",
            "VT_LOG_DIR": "/var/log/voice-tutor",
        },
    ),
    (
        "every variable empty: every default",
        {f"VT_{name.upper()}": "" for name in Settings.model_fields},
    ),
    (
        "the lowest values in range",
        {"VT_PORT": "1", "VT_LLM_TEMPERATURE": "0", "VT_TTS_SPEED": "0.7", "VT_MAX_TURN_S": "30"},
    ),
    (
        "the highest values in range",
        {
            "VT_PORT": "65535",
            "VT_LLM_TEMPERATURE": "2",
            "VT_TTS_SPEED": "1.3",
            "VT_MAX_TURN_S": "300",
        },
    ),
    ("an integer with a zero fraction", {"VT_PORT": "9000.0", "VT_MAX_TURN_S": "120.000"}),
    ("an integer with a plus sign", {"VT_PORT": "+9000"}),
    ("an integer between spaces", {"VT_PORT": " 9000 "}),
    ("a float written as an integer", {"VT_TTS_SPEED": "1", "VT_LLM_TEMPERATURE": "2"}),
    ("a float without its leading zero", {"VT_LLM_TEMPERATURE": ".5"}),
    ("a float with an exponent", {"VT_LLM_TEMPERATURE": "1e0"}),
    ("a float between spaces", {"VT_LLM_TEMPERATURE": " 1.5 "}),
    (
        "paths and the database with spaces and accents",
        {
            "VT_NOTES_DIR": "/home/José Pérez/Documents/voice tutor",
            "VT_DATABASE_URL": "sqlite:////home/José Pérez/.local/share/voice tutor/voice-tutor.db",
            "VT_SECRET_KEY_FILE": "/home/José Pérez/.local/share/voice tutor/secret.key",
            "VT_SPEECH_MODELS_DIR": "/home/José Pérez/.local/share/voice tutor/models",
            "VT_LOG_DIR": "/home/José Pérez/.local/share/voice tutor/logs",
        },
    ),
    ("a relative database path", {"VT_DATABASE_URL": "sqlite:///data/voice-tutor.db"}),
    (
        "URLs are normalized as pydantic's HttpUrl does",
        {
            "VT_LLM_BASE_URL": "HTTP://LLM:8080/v1/",
            "VT_STT_BASE_URL": "http://localhost:80/v1",
            "VT_STT_GPU_BASE_URL": "http://[::1]:8002/v1",
            "VT_TTS_BASE_URL": "https://tts.example:443",
            "VT_PRON_BASE_URL": "http://pron:8001",
        },
    ),
    ("a three-letter native language", {"VT_LEARNER_L1": "spa"}),
    ("an empty JSON list of origins", {"VT_CORS_ORIGINS": "[]"}),
    ("a JSON list of origins between spaces", {"VT_CORS_ORIGINS": ' ["http://a.example"] '}),
    ("a JSON list of one origin", {"VT_CORS_ORIGINS": '["tauri://localhost"]'}),
    (
        "the external profile and the critical log level",
        {"VT_PROFILE": "external", "VT_LOG_LEVEL": "CRITICAL"},
    ),
    ("the amd profile", {"VT_PROFILE": "amd", "VT_LOG_LEVEL": "WARNING"}),
    ("the error log level", {"VT_LOG_LEVEL": "ERROR"}),
    (
        "the ollama provider",
        {"VT_LLM_PROVIDER": "ollama", "VT_LLM_BASE_URL": "http://host.docker.internal:11434"},
    ),
    ("the gemini provider", {"VT_LLM_PROVIDER": "gemini"}),
    ("the openai provider", {"VT_LLM_PROVIDER": "openai"}),
    ("the anthropic-compatible provider", {"VT_LLM_PROVIDER": "anthropic_compatible"}),
    ("a secret key is kept as written", {"VT_SECRET_KEY": " not base64 $x "}),
    (
        "variables the api does not know are ignored",
        {
            "VT_PRON_PORT": "not a port",
            "VT_PRON_LOG_LEVEL": "nope",
            "VT_LLM_HF_REPO": "ggml-org/gemma-3-4b-it-GGUF",
            "VT_LLM_CTX_SIZE": "abc",
            "VT_NOPE": "1",
        },
    ),
    (
        "variables without the prefix are ignored",
        {"PORT": "1", "HOST": "0.0.0.0", "LLM_MODEL": "x", "KEEP_AUDIO": "maybe"},  # noqa: S104
    ),
    ("variable names in any letter case", {"vt_port": "9000", "Vt_Llm_Model": "lower-case"}),
]

REFUSED: list[Case] = [
    # test_config.py's test_invalid_values_fail_at_startup
    ("an unknown level", {"VT_LEARNER_LEVEL": "D1"}),
    ("an unknown profile", {"VT_PROFILE": "tpu"}),
    ("a speed above the range", {"VT_TTS_SPEED": "3"}),
    ("a URL that is not one", {"VT_LLM_BASE_URL": "not a url"}),
    ("an unknown provider", {"VT_LLM_PROVIDER": "mistral"}),
    ("a UI folder that does not exist", {"VT_UI_DIR": "/does/not/exist"}),
    ("a database that is not SQLite", {"VT_DATABASE_URL": "postgresql://db/voice"}),
    ("an unknown speech engine", {"VT_STT_BACKEND": "whisper"}),
    ("a GPU model that is not a file of a repository", {"VT_STT_GPU_MODEL": "ggml-small.bin"}),
    ("a relative GPU models root", {"VT_STT_GPU_MODELS_ROOT": "models"}),
    # test_config.py's test_speech_limits_are_enforced
    ("a turn below the range", {"VT_MAX_TURN_S": "20"}),
    ("a turn above the range", {"VT_MAX_TURN_S": "301"}),
    ("a speed just above the range", {"VT_TTS_SPEED": "1.5"}),
    # more of each constraint
    ("a speed below the range", {"VT_TTS_SPEED": "0.6"}),
    ("a port that is not a number", {"VT_PORT": "abc"}),
    ("port 0", {"VT_PORT": "0"}),
    ("a negative port", {"VT_PORT": "-1"}),
    ("a port above the range", {"VT_PORT": "65536"}),
    ("a port with a fraction", {"VT_PORT": "9000.5"}),
    ("a port with an exponent", {"VT_PORT": "1e3"}),
    ("a port in hexadecimal", {"VT_PORT": "0x10"}),
    ("a turn length that is not a number", {"VT_MAX_TURN_S": "abc"}),
    ("a turn length with a fraction", {"VT_MAX_TURN_S": "120.5"}),
    ("a temperature that is not a number", {"VT_LLM_TEMPERATURE": "abc"}),
    ("a negative temperature", {"VT_LLM_TEMPERATURE": "-0.1"}),
    ("a temperature above the range", {"VT_LLM_TEMPERATURE": "2.1"}),
    ("a temperature that is not a number (NaN)", {"VT_LLM_TEMPERATURE": "nan"}),
    ("an infinite temperature", {"VT_LLM_TEMPERATURE": "inf"}),
    ("a negative infinite temperature", {"VT_LLM_TEMPERATURE": "-inf"}),
    ("a native language in capitals", {"VT_LEARNER_L1": "ES"}),
    ("a native language of four letters", {"VT_LEARNER_L1": "span"}),
    ("a native language of one letter", {"VT_LEARNER_L1": "e"}),
    ("a native language with a newline", {"VT_LEARNER_L1": "es\n"}),
    ("a GPU model with four parts", {"VT_STT_GPU_MODEL": "a/b/c/d"}),
    ("a database URL with a query", {"VT_DATABASE_URL": "sqlite:///data/x.db?mode=ro"}),
    ("a database URL without a path", {"VT_DATABASE_URL": "sqlite:///"}),
    ("a database URL with two slashes", {"VT_DATABASE_URL": "sqlite://data.db"}),
    ("an ftp URL", {"VT_LLM_BASE_URL": "ftp://x"}),
    ("a host and port without a scheme", {"VT_STT_BASE_URL": "localhost:11434"}),
    ("a URL without a host", {"VT_TTS_BASE_URL": "http://"}),
    ("a URL longer than 2083 characters", {"VT_PRON_BASE_URL": f"http://{'a' * 2100}.com/"}),
    ("a profile in capitals", {"VT_PROFILE": "CPU"}),
    ("a log level in lower case", {"VT_LOG_LEVEL": "info"}),
    ("a level in lower case", {"VT_LEARNER_LEVEL": "b1"}),
    ("an unknown explanation language", {"VT_LEARNER_EXPLANATIONS": "spanish"}),
    ("origins as a JSON string", {"VT_CORS_ORIGINS": '"http://a.example"'}),
    ("origins as a JSON object", {"VT_CORS_ORIGINS": '{"a": 1}'}),
    ("two problems at once", {"VT_PORT": "0", "VT_LEARNER_LEVEL": "D1"}),
    (
        "three problems, reported in the fields' order",
        {"VT_TTS_SPEED": "3", "VT_PROFILE": "tpu", "VT_KEEP_AUDIO": "maybe"},
    ),
    ("a lower-case name is reported in capitals", {"vt_port": "abc"}),
]

INTEGER_SPELLINGS = [
    *("1_000", "0_9000", " +9_0 ", "1__0", "_10", "10_", "+_1", "-_1", "1_e5"),
    *("  9000 ", "9000\n", "\t9000", "\N{NO-BREAK SPACE}9000", "9000\N{EM SPACE}", "9 000"),
    *("99999999999999999999999", "-99999999999999999999999", "99999999999999999999999.0"),
    *(
        "-0",
        "+-1",
        "+0009000",
        "00009000",
        "0b10",
        "\N{ARABIC-INDIC DIGIT THREE}",
        "\N{FULLWIDTH DIGIT ONE}\N{FULLWIDTH DIGIT TWO}"
        "\N{FULLWIDTH DIGIT THREE}\N{FULLWIDTH DIGIT FOUR}",
    ),
    *("9000.", "9000.00", ".0", "1_000.0", "1_000.00", "1_000.", "1_.0"),
    *("1.0_0", "9000.0_0", "1_000.0_0", "9000.000000000000000000001"),
]

FLOAT_SPELLINGS = [
    *("1_0", "1_0.5", "1__0", "_1", "1_", "1_.5", "1._5", "1_.", "._5", "_.5", "1._"),
    *("1e1_0", "1_e5", "1e_5", "1e5_", "1e+_5", "1.5_e1", "1._e1", "1__.5", "1.5__e1"),
    *("+_1.5", "n_an", "in_f", "inf_inity", "nan_"),
    *("-nan", "NaN", "INF", "Infinity", "-Infinity", "+inf", "infinite", "1e400", "1e-400"),
    *("1.", "+.5", "-.5", ".", "+1", "--1", "1E0", "1.0e+0", "0x1p0", "1.5e", "e5", "1d0"),
    *(" 1.5\n", "\N{NO-BREAK SPACE}1.5", "\N{ARABIC-INDIC DIGIT ONE}", "\N{FULLWIDTH DIGIT ONE}"),
]

URL = "http://x.com/"
"""The start of the long URLs: 13 bytes."""

EDGES: list[Case] = [
    *((f"VT_PORT={value!r}", {"VT_PORT": value}) for value in INTEGER_SPELLINGS),
    *(
        (f"VT_MAX_TURN_S={value!r}", {"VT_MAX_TURN_S": value})
        for value in ("1_20", "300.000", "120.0_0")
    ),
    *(
        (f"VT_LLM_TEMPERATURE={value!r}", {"VT_LLM_TEMPERATURE": value})
        for value in FLOAT_SPELLINGS
    ),
    *((f"VT_TTS_SPEED={value!r}", {"VT_TTS_SPEED": value}) for value in ("0._95", "1_.0", "nan")),
    *(
        (f"VT_KEEP_AUDIO={value!r}", {"VT_KEEP_AUDIO": value})
        for value in (" true", "true ", "\ttrue", "TrUe", "yes\n")
    ),
    *((f"VT_PROFILE={value!r}", {"VT_PROFILE": value}) for value in ("cpu ", " cpu", "Cpu")),
    *((f"VT_LEARNER_L1={value!r}", {"VT_LEARNER_L1": value}) for value in ("és", "e s", "ab\n")),
    *(
        (f"VT_STT_GPU_MODEL={value!r}", {"VT_STT_GPU_MODEL": value})
        for value in ("org/name/file\n", "a//c", "/a/b", "a/b/")
    ),
    *(
        (f"VT_STT_GPU_MODELS_ROOT={value!r}", {"VT_STT_GPU_MODELS_ROOT": value})
        for value in ("/", "//models", " /models")
    ),
    *(
        (f"VT_DATABASE_URL={value!r}", {"VT_DATABASE_URL": value})
        for value in (
            "sqlite:////",
            "sqlite:///a\n",
            "sqlite:///?",
            "SQLITE:///a.db",
            " sqlite:///a.db",
        )
    ),
    # Python's `Path` drops `.` parts and repeated or trailing separators (a leading `//` is
    # left out: Python keeps it, the Rust api does not, as ruled).
    *(
        (f"VT_NOTES_DIR={value!r}", {"VT_NOTES_DIR": value})
        for value in (
            "data/./notes/",
            "./data",
            "data//notes",
            ".",
            "./",
            "a/../b",
            "///x",
            "data/notes/.",
            "~/notes",
            " spaced ",
        )
    ),
    *(
        (f"VT_CORS_ORIGINS={value!r}", {"VT_CORS_ORIGINS": value})
        for value in ("null", '["a", 1, null]', '[["a"]]', '["a","a"]', "[true]", "1")
    ),
    # HttpUrl: at most 2083 bytes of input (before it is parsed), then the url crate.
    ("a URL of 2083 bytes", {"VT_LLM_BASE_URL": URL + "a" * (2083 - len(URL))}),
    ("a URL of 2084 bytes", {"VT_LLM_BASE_URL": URL + "a" * (2084 - len(URL))}),
    ("a URL of 2083 bytes in 1048 characters", {"VT_LLM_BASE_URL": URL + "é" * 1035}),
    ("a URL of 2085 bytes in 1049 characters", {"VT_LLM_BASE_URL": URL + "é" * 1036}),
    ("a URL longer than 2083 once encoded", {"VT_LLM_BASE_URL": URL + "a b" * 333}),
    ("a URL of 2084 bytes with its trailing space", {"VT_LLM_BASE_URL": URL + "a" * 2070 + " "}),
    ("an international domain", {"VT_LLM_BASE_URL": "http://Bücher.example/v1"}),
    ("a space in the path", {"VT_LLM_BASE_URL": "http://x.com/a b/"}),
    ("a space in the password", {"VT_LLM_BASE_URL": "http://user:pa ss@host/"}),
    ("dot segments, a query and a fragment", {"VT_LLM_BASE_URL": "HTTPS://X.COM:443/a/../b?q=1#f"}),
    ("a tab inside the URL", {"VT_LLM_BASE_URL": "http://x.com/\tv1"}),
    ("spaces around the URL", {"VT_LLM_BASE_URL": "  http://x.com/v1  "}),
    ("backslashes", {"VT_LLM_BASE_URL": "http:\\\\x.com\\v1"}),
    ("three slashes", {"VT_LLM_BASE_URL": "http:///x.com/v1"}),
    ("no slashes", {"VT_LLM_BASE_URL": "http:x.com"}),
    ("an empty port", {"VT_LLM_BASE_URL": "http://x.com:/v1"}),
    ("a short IPv4 address", {"VT_LLM_BASE_URL": "http://127.1:8080/"}),
    ("a zero-width space in the host", {"VT_LLM_BASE_URL": "http://x\N{ZERO WIDTH SPACE}.com/"}),
    ("an invalid port", {"VT_LLM_BASE_URL": "http://x.com:99999/"}),
    ("an invalid IPv6 address", {"VT_LLM_BASE_URL": "http://[::1/"}),
    ("an invalid IPv4 address", {"VT_LLM_BASE_URL": "http://256.256.256.256/"}),
    ("a space in the host", {"VT_LLM_BASE_URL": "http://a b.com/"}),
    ("an invalid punycode host", {"VT_LLM_BASE_URL": "http://xn--a.com/"}),
    ("a bad percent sign in the host", {"VT_LLM_BASE_URL": "http://%zz.com/"}),
    ("a scheme alone", {"VT_LLM_BASE_URL": "https:"}),
]

BOOLEAN_SPELLINGS = [
    *("true", "false", "1", "0", "yes", "no", "on", "off"),
    *("TRUE", "False", "YES", "No", "ON", "Off", "oN", "yEs"),
    *("t", "f", "y", "n", "T", "F", "Y", "N"),
    # refused
    *("2", "-1", "enabled", "tru", "none", "null", "1.0"),
]

DOTENV: list[DotenvCase] = [
    (
        "the environment wins over the file",
        {"VT_PORT": "9001"},
        "VT_PORT=9000\nVT_LLM_MODEL=from-the-file\n",
    ),
    (
        "an empty environment value leaves the file's",
        {"VT_PORT": ""},
        "VT_PORT=9000\n",
    ),
    (
        "an empty value in the file means the default",
        {},
        "VT_PORT=\nVT_UI_DIR=\nVT_SECRET_KEY=\nVT_LLM_API_KEY=\nVT_CORS_ORIGINS=\n",
    ),
    (
        "keys without the prefix are ignored",
        {"PORT": "2"},
        "PORT=1\nHOST=0.0.0.0\nLLM_MODEL=not-prefixed\nKEEP_AUDIO=maybe\n",
    ),
    (
        "keys the api does not know are ignored",
        {},
        "VT_LLM_HF_REPO=x\nVT_LLM_CTX_SIZE=abc\nVT_PRON_LOG_LEVEL=nope\nVT_PRON_PORT=x\n",
    ),
    (
        "the file's syntax",
        {},
        "# a comment\n"
        "\n"
        "export VT_PORT=9003\n"
        'VT_LLM_MODEL="qwen 3"\n'
        "VT_TTS_VOICE='am_michael'\n"
        "VT_HOST = 0.0.0.0 \n"
        "# VT_LEARNER_L1=fr\n"
        "VT_TTS_MODEL=kokoro # a comment after the value\n"
        "VT_STT_MODEL=a#b\n"
        'VT_LLM_API_KEY="quoted # not a comment"\n'
        'VT_CORS_ORIGINS=\'["http://a.example","http://b.example"]\'\n',
    ),
    (
        "paths with spaces and accents",
        {},
        'VT_NOTES_DIR="/home/José Pérez/Documents/voice tutor"\n'
        "VT_LOG_DIR=/home/José Pérez/logs\n"
        "VT_DATABASE_URL='sqlite:////home/José Pérez/voice tutor.db'\n"
        'VT_SECRET_KEY_FILE="/home/José Pérez/secret.key"\n',
    ),
    (
        "Windows line endings",
        {},
        "VT_PORT=9006\r\nVT_LLM_MODEL=crlf\r\n",
    ),
    (
        "a dollar sign is kept",
        {},
        "VT_LLM_API_KEY=ab$cd\nVT_SECRET_KEY=\"p$ss\"\nVT_LLM_MODEL='m$x'\n",
    ),
    (
        "a braced name takes an earlier line's value",
        {},
        "VOICE_TUTOR_TEST_ROOT=/srv/voice-tutor\nVT_NOTES_DIR=${VOICE_TUTOR_TEST_ROOT}/notes\n",
    ),
    (
        "the last of a repeated key wins",
        {},
        "VT_PORT=9004\nVT_PORT=9005\n",
    ),
    (
        "names in any letter case",
        {},
        "vt_port=9002\nVt_Tts_Voice=bm_george\n",
    ),
    (
        "the environment wins in any letter case",
        {"vt_llm_model": "from-the-environment"},
        "VT_LLM_MODEL=from-the-file\n",
    ),
    (
        "a bad value in the file is reported",
        {},
        "VT_PORT=abc\nVT_LEARNER_LEVEL=D1\n",
    ),
    (
        "a bad value in the file is hidden by the environment's",
        {"VT_PORT": "9007"},
        "VT_PORT=abc\n",
    ),
    # python-dotenv's parser (dotenv/parser.py), case by case.
    (
        "double-quoted escapes, and an unknown one kept",
        {},
        r"""VT_LLM_MODEL="a\nb\tc\"d\\e\af\vg\qh\'i\bj\fk\rl" """ + "\n",
    ),
    (
        "single-quoted escapes are only a quote and a backslash",
        {},
        r"""VT_LLM_MODEL='a\'b\\c\nd\"e\$f'""" + "\n",
    ),
    (
        "a quoted value spans lines",
        {},
        "VT_LLM_MODEL=\"line one\nline two\"\nVT_TTS_VOICE='a\nb'\nVT_PORT=9001\n",
    ),
    (
        "a line break inside quotes is read as a newline",
        {},
        'VT_LLM_MODEL="a\r\nb"\r\nVT_TTS_VOICE="c\rd"\n',
    ),
    (
        "a # after the equals sign and a space starts a comment",
        {},
        "VT_LLM_MODEL= # a comment\nVT_TTS_VOICE=#x\n"
        "VT_TTS_MODEL=\t# a comment\nVT_STT_MODEL=   \n",
    ),
    (
        "a name without a value hides an earlier value",
        {},
        "VT_PORT=9000\nVT_PORT\nVT_TTS_VOICE=bf_emma\nvt_tts_voice\nVT_HOST\nVT_HOST=0.0.0.0\n",
    ),
    (
        "a name without a value leaves the environment's",
        {"VT_LLM_MODEL": "from-the-environment"},
        "VT_LLM_MODEL\n",
    ),
    (
        "a braced name with a default",
        {"VOICE_TUTOR_TEST_MODEL": "from-the-environment", "VOICE_TUTOR_TEST_EMPTY": ""},
        "VT_LLM_MODEL=${VOICE_TUTOR_TEST_UNSET:-fallback}\n"
        "VT_TTS_MODEL=${VOICE_TUTOR_TEST_MODEL:-fallback}\n"
        "VT_TTS_VOICE=${VOICE_TUTOR_TEST_EMPTY:-bf_emma}\n"
        "VT_STT_MODEL=${VOICE_TUTOR_TEST_UNSET:-a:b-c}\n",
    ),
    (
        "an earlier line wins over the environment",
        {"VOICE_TUTOR_TEST_MODEL": "from-the-environment"},
        "VOICE_TUTOR_TEST_MODEL=from-the-file\nVT_LLM_MODEL=${VOICE_TUTOR_TEST_MODEL}\n",
    ),
    (
        "a later line is not seen",
        {},
        "VT_LLM_MODEL=${VOICE_TUTOR_TEST_LATER}x\nVOICE_TUTOR_TEST_LATER=later\n",
    ),
    (
        "an unset or empty name gives nothing",
        {},
        "VT_LLM_MODEL=a${VOICE_TUTOR_TEST_UNSET}b\nVT_TTS_MODEL=a${}b\n",
    ),
    (
        "a name without a value gives nothing, not its default",
        {},
        "VOICE_TUTOR_TEST_BARE\nVT_LLM_MODEL=a${VOICE_TUTOR_TEST_BARE:-default}b\n",
    ),
    (
        "an unterminated or malformed brace is kept",
        {},
        "VT_LLM_MODEL=a${VOICE_TUTOR_TEST_MODEL\nVT_TTS_MODEL=a${X:b}\nVT_STT_MODEL=a$b{c}\n",
    ),
    (
        "names are resolved inside quotes too",
        {"VOICE_TUTOR_TEST_MODEL": "m"},
        "VT_LLM_MODEL='${VOICE_TUTOR_TEST_MODEL}'\nVT_TTS_MODEL=\"<${VOICE_TUTOR_TEST_MODEL}>\"\n",
    ),
    (
        "an unterminated quote skips its line",
        {},
        "VT_LLM_MODEL=\"unterminated\nVT_PORT=9001\nVT_TTS_VOICE='open\nVT_HOST=0.0.0.0\n",
    ),
    (
        "a quote closed on a later line takes the lines between",
        {},
        'VT_LLM_MODEL="open\nVT_PORT=9001\nVT_TTS_VOICE="bf_emma"\nVT_HOST=0.0.0.0\n',
    ),
    (
        "an escaped closing quote leaves the value open",
        {},
        'VT_LLM_MODEL="a\\"\nVT_PORT=9001\n',
    ),
    (
        "a byte order mark",
        {},
        "\ufeffVT_PORT=9007\n",
    ),
    (
        "single-quoted names",
        {},
        "'VT_PORT'=9000\n'VT_LLM_MODEL' = quoted-name\n",
    ),
    (
        "export with several spaces or a tab",
        {},
        "export    VT_PORT=9000\nexport\tVT_HOST=0.0.0.0\n",
    ),
    (
        "a bare export line",
        {},
        "export\nVT_PORT=9001\nexport VT_LLM_MODEL\n",
    ),
    (
        "garbage after a closing quote skips the line",
        {},
        'VT_PORT="9000"x\nVT_HOST=0.0.0.0\n'
        "VT_LLM_MODEL=\"m\" # a comment\nVT_TTS_VOICE='bf_emma'  \n",
    ),
    (
        "a tab before # starts a comment",
        {},
        "VT_LLM_MODEL=kokoro\t# a comment\nVT_TTS_VOICE=bf_emma\t#\n",
    ),
    (
        "old Mac line endings",
        {},
        "VT_PORT=9006\rVT_LLM_MODEL=cr\r",
    ),
    (
        "an equals sign inside a value, and quotes inside an unquoted one",
        {},
        "VT_LLM_MODEL=a=b\nVT_TTS_MODEL=a\"b'c\n",
    ),
    (
        "empty quotes mean the default",
        {},
        "VT_PORT=\"\"\nVT_TTS_VOICE=''\n",
    ),
    (
        "a name and a value without an equals sign skip the line",
        {},
        "VT_PORT 9000\nVT_HOST=0.0.0.0\n",
    ),
    (
        "comments and indentation",
        {},
        "#VT_PORT=9000\n   # VT_HOST=x\n   VT_LLM_MODEL=indented\n\t\n",
    ),
    (
        "non-breaking spaces around the equals sign",
        {},
        "VT_PORT\u00a0=\u00a09000\u00a0\n",
    ),
    (
        "an empty later value of the same name means the default",
        {},
        "VT_PORT=9000\nVT_PORT=\n",
    ),
    (
        "an empty later value in other letters leaves the earlier one",
        {},
        "VT_PORT=9000\nvt_port=\n",
    ),
    (
        "a later name in other letters wins",
        {},
        "VT_PORT=9000\nvt_port=9001\n",
    ),
    (
        "a backslash before a dollar sign is kept",
        {},
        'VT_LLM_MODEL="cost \\$5"\n',
    ),
]


@contextmanager
def _environment(environment: Environment) -> Iterator[None]:
    """The process environment without any `VT_*` variable, plus `environment`."""
    saved = dict(os.environ)
    try:
        for name in list(os.environ):
            if name.upper().startswith("VT_"):
                del os.environ[name]
        os.environ.update(environment)
        yield
    finally:
        os.environ.clear()
        os.environ.update(saved)


def _value(value: object) -> Any:
    match value:
        case None | bool() | int() | str():
            return value
        case float():
            return repr(value)
        case SecretStr():
            return value.get_secret_value()
        case HttpUrl() | Path():
            return str(value)
        case tuple():
            return list(value)
        case _:
            raise TypeError(f"no golden form for {type(value).__name__}")


def dump(settings: Settings) -> dict[str, Any]:
    return {name: _value(getattr(settings, name)) for name in Settings.model_fields}


def _problems(error: ValidationError) -> list[dict[str, str]]:
    problems = []
    for issue in error.errors(include_url=False):
        loc = issue["loc"]
        # Only an origin of the list has a deeper location; it is reported on the variable.
        assert len(loc) == 1 or loc[0] == "cors_origins", f"no single variable for {loc}"
        problems.append({"variable": f"VT_{str(loc[0]).upper()}", "message": issue["msg"]})
    return problems


def _outcome(environment: Environment, dotenv: Path | None) -> dict[str, Any]:
    with _environment(environment):
        try:
            settings = Settings(_env_file=dotenv)
        except ValidationError as error:
            return {"problems": _problems(error)}
    return {"settings": dump(settings)}


def _dotenv_outcome(environment: Environment, text: str) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as folder:
        dotenv = Path(folder) / ".env"
        dotenv.write_text(text, encoding="utf-8", newline="")
        return _outcome(environment, dotenv)


def _boolean(spelling: str) -> dict[str, Any]:
    outcome = _outcome({"VT_KEYRING": spelling, "VT_KEEP_AUDIO": spelling}, None)
    if "problems" in outcome:
        return {"spelling": spelling, "problems": outcome["problems"]}
    keyring, keep_audio = outcome["settings"]["keyring"], outcome["settings"]["keep_audio"]
    assert keyring == keep_audio, spelling
    return {"spelling": spelling, "value": keyring}


def _directory_problems() -> dict[str, str]:
    messages: dict[str, str] = {}
    with tempfile.TemporaryDirectory() as folder:
        a_file = Path(folder) / "a-file"
        a_file.write_text("", encoding="utf-8")
        paths = {"missing": Path(folder) / "missing", "a file": a_file}
        for what, path in paths.items():
            for variable in ("VT_UI_DIR", "VT_LOCAL_ENGINES_DIR"):
                outcome = _outcome({variable: str(path)}, None)
                [problem] = outcome["problems"]
                assert problem["variable"] == variable, outcome
                assert messages.setdefault(what, problem["message"]) == problem["message"]
    return messages


def _unique(names: list[str], section: str) -> None:
    duplicates = sorted({name for name in names if names.count(name) > 1})
    assert not duplicates, f"{section}: duplicate case names {duplicates}"


def main() -> None:
    defaults = _outcome({}, None)["settings"]
    assert _outcome({}, ENV_EXAMPLE)["settings"] == defaults, ".env.example must give the defaults"
    with tempfile.TemporaryDirectory() as folder:
        # A folder at the `.env` path is no file: pydantic-settings skips it.
        assert _outcome({}, Path(folder))["settings"] == defaults

    accepted = []
    for name, environment in ACCEPTED:
        outcome = _outcome(environment, None)
        assert "settings" in outcome, f"{name}: refused {outcome}"
        accepted.append({"name": name, "environment": environment, **outcome})
    refused = []
    for name, environment in REFUSED:
        outcome = _outcome(environment, None)
        assert "problems" in outcome, f"{name}: accepted"
        refused.append({"name": name, "environment": environment, **outcome})
    edges = [
        {"name": name, "environment": environment, **_outcome(environment, None)}
        for name, environment in EDGES
    ]
    dotenv = [
        {"name": name, "environment": environment, "dotenv": text}
        | _dotenv_outcome(environment, text)
        for name, environment, text in DOTENV
    ]
    _unique([name for name, _ in ACCEPTED], "accepted")
    _unique([name for name, _ in REFUSED], "refused")
    _unique([name for name, _ in EDGES], "edges")
    _unique([name for name, _, _ in DOTENV], "dotenv")

    golden = {
        "defaults": defaults,
        "accepted": accepted,
        "refused": refused,
        "edges": edges,
        "booleans": [_boolean(spelling) for spelling in BOOLEAN_SPELLINGS],
        "dotenv": dotenv,
        "directory_problems": _directory_problems(),
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        f"{len(accepted)} accepted, {len(refused)} refused, {len(edges)} edges, "
        f"{len(BOOLEAN_SPELLINGS)} booleans, {len(dotenv)} dotenv cases"
    )


if __name__ == "__main__":
    main()
