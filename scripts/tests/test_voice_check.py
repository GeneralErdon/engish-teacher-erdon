"""`scripts/voice_check.py`: the eight sentences of the listening test, spoken by the pinned
`llama-server` with Kokoro, and a page to listen to them (`compare.html`).

All offline, and nothing real runs:
- `llama-server` is a stub script in a fake engines folder (`<engines>/llama/llama-server`, as
  `just engines` lays it out). It records how it was launched (its arguments, and the preset file
  when it is given one) and every request, and answers as the router does on the pinned build:
  `/health` says 503 "Loading model" once and then 200; `/v1/audio/speech` streams raw PCM16 at
  24 kHz (`audio/pcm;rate=24000;bits=16`, chunked) whose length and samples follow from the text,
  250 samples a character; a key it was given (`LLAMA_API_KEY` or `--api-key`) is required on
  every route but `/health`. It can also be told to exit at start, to fail every speech request,
  or to take its time over each one (a run to interrupt mid-request);
- the models folder is a Hugging Face cache holding a fake Kokoro (`ggml-org/Kokoro-82M-GGUF`: the
  model and its `mmproj`), laid out as `hf_hub_download` leaves it at a pinned commit (the test
  models cache: no `refs/main`) or as the app's own download does (`refs/main` names the snapshot),
  with one snapshot or several (each revision's files differ);
- the reference recordings are small WAV files written here.

What the api sends for speech in local mode, which the script mirrors (the voice the app speaks
with, at the app's default speed through the calibrated factor):
- `container.py:292-303`: `OpenAITextToSpeech` on the router's `/v1`, `extra_body={"stream_format":
  "audio"}`, `speed_factor=LOCAL_VOICE_SPEED_FACTOR`, `model_aliases={LOCAL_VOICE.model_id:
  KOKORO_ALIAS}`; the default voice `af_heart` (`container.py:321`) and speed `settings.tts_speed`
  (`config.py:72`, 0.95);
- `adapters/openai_tts.py:42-48`: POST `<router>/v1/audio/speech` with `model` (the alias),
  `voice`, `input`, `response_format: "pcm"`, `speed = voice.speed * speed_factor` and the extra
  body (Kokoro's catalog entry has no `sample_rate`). `tests/unit/test_openai_tts.py` pins that
  body.

The eight sentences come from the maintainer's listening test (2026-12-03, the spec's "What the
listening test used"), whose page listed them; Speaches' eight WAVs at speed 0.95 add up to
40.32 s, the spec's 40.3 s.

Spec: "The wiring in local mode" (the voice, its speed), "To verify first" (the builder regenerates
the eight sentences with the pinned build; the maintainer listens to them before merging).
"""

import array
import base64
import contextlib
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time
import wave
from collections.abc import Iterator, Mapping, Sequence
from dataclasses import dataclass, field
from html.parser import HTMLParser
from pathlib import Path
from types import FrameType
from typing import Any
from urllib.parse import unquote_to_bytes, urlsplit
from urllib.request import url2pathname

import pytest
import voice_check

import vt_api.domain.speech as speech_domain
from vt_api.config import Settings
from vt_api.domain.speech import KOKORO_ALIAS, KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, LOCAL_VOICE
from vt_contracts.audio import OUTPUT_SAMPLE_RATE_HZ

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "voice_check.py"
WINDOWS = sys.platform == "win32"
EXE = ".exe" if WINDOWS else ""

LISTENING_TEST = [
    "Hi! I'm your English tutor. What would you like to talk about today?",
    'Great job. Just one small correction: we say "I have lived here for three years", '
    'not "I live here since three years".',
    "Did you read the article I mentioned? I read it yesterday, and I'd love to hear what you "
    "think.",
    "The meeting moved to 3:30 p.m. on Tuesday, November 4th, so we have about forty-five minutes.",
    'Let\'s practise the "th" sound: think, though, thorough, and throughout.',
    "My friend Siobhan from Edinburgh keeps her notes in Obsidian, and Nguyen prefers Notion.",
    "If you're not sure, try rephrasing it: could you tell me where the station is?",
    "Wow, that's interesting! How did you feel when it happened? Were you nervous, or excited?",
]
"""The listening test's eight tutor sentences, in its order."""

APP_SPEED: float = Settings.model_fields["tts_speed"].default
"""The app's default speed setting (`config.py:72`): the speed the learner starts with."""
APP_VOICE = "af_heart"
"""Local mode's default voice (`container.py:321`)."""
SPEECH_ROUTE = "/v1/audio/speech"
"""Where the api asks the router to speak: the router's `/v1` plus the SDK's `/audio/speech`."""

KOKORO_REVISION = "ed4a98eab16351c7d803ff011e88267a5b036666"
"""The commit the engine tests pin Kokoro at (`services/api/tests/engines/conftest.py`)."""
OTHER_REVISION = "1111111111111111111111111111111111111111"
"""Another revision of Kokoro in the same cache (an older or a newer download)."""
SAMPLES_PER_CHAR = 250
"""How much audio the stub makes: 250 samples a character, so the eight sentences (700
characters) last 7.29 s at 24 kHz."""
RUN_TIMEOUT_S = 60
"""Longest a run of `main` may take against the stub before the test gives up on it."""

needs_stub = pytest.mark.skipif(WINDOWS, reason="the stub llama-server is a shell script")

# ---------------------------------------------------------------- the stub llama-server

STUB = r'''
import array
import io
import json
import os
import sys
import threading
import time
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONFIG = json.loads((HERE / "llama.json").read_text(encoding="utf-8"))
ARGV = sys.argv[1:]
LOCK = threading.Lock()
STATE = {"health": 0, "speech": 0}


def record(entry):
    with LOCK, open(CONFIG["calls"], "a", encoding="utf-8") as calls:
        calls.write(json.dumps(entry) + "\n")


def option(*names):
    for index, argument in enumerate(ARGV):
        for name in names:
            if argument == name and index + 1 < len(ARGV):
                return ARGV[index + 1]
            if argument.startswith(name + "="):
                return argument[len(name) + 1 :]
    return None


def pcm_for(text):
    """Whole 16-bit samples: as many as the text asks for, with values that follow from it."""
    count = CONFIG["samples_per_char"] * len(text)
    values = ((index * 37 + len(text) * 101) % 20000 - 10000 for index in range(count))
    samples = array.array("h", values)
    if sys.byteorder == "big":
        samples.byteswap()
    return samples.tobytes()


def wav_for(pcm):
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(24000)
        wav.writeframes(pcm)
    return buffer.getvalue()


if any(flag in ARGV for flag in ("--version", "--list-devices", "--help", "-h")):
    record({"kind": "info", "argv": ARGV})
    print("version: 12556 (0000000)", file=sys.stderr)
    print("built with a stub for x86_64-linux-gnu", file=sys.stderr)
    sys.exit(0)

PRESET = None
if option("--models-preset"):
    try:
        PRESET = Path(option("--models-preset")).read_text(encoding="utf-8")
    except OSError as error:
        PRESET = f"(unreadable: {error})"
KEY = option("--api-key") or os.environ.get("LLAMA_API_KEY")
record(
    {
        "kind": "launch",
        "argv": ARGV,
        "cwd": os.getcwd(),
        "pid": os.getpid(),
        "preset": PRESET,
        "key": KEY,
    }
)
if CONFIG["exit_at_start"]:
    print("stub llama-server: told to fail at start", file=sys.stderr)
    sys.exit(CONFIG["exit_at_start"])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        pass

    def _send(self, status, payload, content_type="application/json", chunked=False):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Connection", "close")
        if chunked:  # as the router streams speech
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for start in range(0, len(payload), 4097):
                piece = payload[start : start + 4097]
                self.wfile.write(b"%X\r\n" % len(piece) + piece + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
        else:
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        self.close_connection = True

    def _json(self, status, value):
        self._send(status, json.dumps(value).encode())

    def _error(self, status, message):
        self._json(status, {"error": {"code": status, "message": message}})

    def _handle(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            body = json.loads(raw) if raw else None
        except ValueError:
            body = raw.decode("utf-8", "replace")
        path = self.path.split("?", 1)[0]
        record(
            {
                "kind": "request",
                "method": self.command,
                "path": self.path,
                "authorization": self.headers.get("Authorization"),
                "body": body,
            }
        )
        if path in ("/health", "/v1/health"):
            with LOCK:
                STATE["health"] += 1
                loading = STATE["health"] == 1
            if loading:
                return self._error(503, "Loading model")
            return self._json(200, {"status": "ok"})
        if KEY and self.headers.get("Authorization") != f"Bearer {KEY}":
            return self._error(401, "Invalid API Key")
        if self.command == "GET" and path in ("/models", "/v1/models"):
            return self._json(200, {"object": "list", "data": [{"id": "kokoro"}]})
        if self.command == "POST" and path == "/models/load":
            return self._json(200, {"success": True})
        if self.command == "GET" and path == "/props":
            return self._json(200, {"voices": ["af_heart", "bm_george"]})
        if self.command == "POST" and path in ("/v1/audio/speech", "/audio/speech"):
            time.sleep(CONFIG["speech_delay_s"])
            if CONFIG["speech_status"]:
                return self._error(CONFIG["speech_status"], "stub llama-server: told to fail")
            if not isinstance(body, dict) or not isinstance(body.get("input"), str):
                return self._error(400, "a JSON body with an input is required")
            pcm = pcm_for(body["input"])
            with LOCK:
                STATE["speech"] += 1
                file = HERE / f"speech-{STATE['speech']}.pcm"
            file.write_bytes(pcm)
            record({"kind": "speech", "text": body["input"], "pcm": str(file)})
            response_format = body.get("response_format")
            if response_format == "pcm":
                return self._send(200, pcm, "audio/pcm;rate=24000;bits=16", chunked=True)
            if response_format == "wav":
                return self._send(200, wav_for(pcm), "audio/wav", chunked=True)
            return self._error(400, f"the stub speaks pcm or wav, not {response_format!r}")
        return self._error(404, "File Not Found")

    do_GET = _handle
    do_POST = _handle


HOST = option("--host") or os.environ.get("LLAMA_ARG_HOST") or "127.0.0.1"
PORT = int(option("--port") or os.environ.get("LLAMA_ARG_PORT") or 8080)
SERVER = ThreadingHTTPServer((HOST, PORT), Handler)
SERVER.daemon_threads = True
print(f"stub llama-server: listening on http://{HOST}:{PORT}", file=sys.stderr, flush=True)
SERVER.serve_forever()
'''


def _gone(pid: int) -> bool:
    """The process has ended (a zombie has: it only waits to be reaped)."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    try:
        status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
    except OSError:
        return True
    return "\nState:\tZ" in status


def _stopped(pid: int, timeout_s: float = 5.0) -> bool:
    deadline = time.monotonic() + timeout_s
    while not _gone(pid):
        if time.monotonic() > deadline:
            return False
        time.sleep(0.05)
    return True


@dataclass
class Llama:
    """The stub llama-server, in the fake engines folder `engines`."""

    engines: Path
    folder: Path

    @property
    def calls(self) -> Path:
        return self.folder / "calls.jsonl"

    def configure(
        self, *, exit_at_start: int = 0, speech_status: int = 0, speech_delay_s: float = 0
    ) -> None:
        """`exit_at_start`: the status it exits with before it listens (0: it serves).
        `speech_status`: the status of every speech request (0: it speaks).
        `speech_delay_s`: how long it takes over each speech request before it answers."""
        config = {
            "calls": str(self.calls),
            "samples_per_char": SAMPLES_PER_CHAR,
            "exit_at_start": exit_at_start,
            "speech_status": speech_status,
            "speech_delay_s": speech_delay_s,
        }
        (self.folder / "llama.json").write_text(json.dumps(config), encoding="utf-8")

    @property
    def records(self) -> list[dict[str, Any]]:
        if not self.calls.exists():
            return []
        lines = self.calls.read_text(encoding="utf-8").splitlines()
        return [json.loads(line) for line in lines]

    def _of_kind(self, kind: str) -> list[dict[str, Any]]:
        return [record for record in self.records if record["kind"] == kind]

    @property
    def launches(self) -> list[dict[str, Any]]:
        """Each start as a server: `argv`, `cwd`, `pid`, `preset` (its text) and `key`."""
        return self._of_kind("launch")

    @property
    def speech_requests(self) -> list[dict[str, Any]]:
        """Each request for speech: `method`, `path`, `authorization` and its JSON `body`."""
        return [
            record
            for record in self._of_kind("request")
            if record["path"].split("?", 1)[0].endswith("/audio/speech")
        ]

    def spoken(self) -> dict[str, bytes]:
        """The PCM it answered for each text."""
        return {
            record["text"]: Path(record["pcm"]).read_bytes() for record in self._of_kind("speech")
        }

    def stop_leftovers(self) -> None:
        """Ends any stub a failing run left behind."""
        for launch in self.launches:
            if not _gone(launch["pid"]):
                with contextlib.suppress(ProcessLookupError):
                    os.kill(launch["pid"], signal.SIGKILL)


@pytest.fixture
def llama(tmp_path: Path) -> Iterator[Llama]:
    """The stub at `<tmp>/engines/llama/llama-server`, where `just engines` puts the real one."""
    if WINDOWS:
        pytest.skip("the stub llama-server is a shell script")
    engines = tmp_path / "engines"
    (engines / "llama").mkdir(parents=True)
    folder = tmp_path / "stub-llama"
    folder.mkdir()
    script = folder / "stub_llama.py"
    script.write_text(STUB, encoding="utf-8")
    stub = Llama(engines, folder)
    stub.configure()
    binary = engines / "llama" / "llama-server"
    command = f"{shlex.quote(sys.executable)} -I {shlex.quote(str(script))}"
    binary.write_text(f'#!/bin/sh\nexec {command} "$@"\n', encoding="utf-8")
    binary.chmod(0o755)
    yield stub
    stub.stop_leftovers()


class MainHungError(BaseException):
    """`main` ran past `RUN_TIMEOUT_S`. A BaseException, so no `except OSError` in the script
    can swallow it."""


@pytest.fixture(autouse=True)
def watchdog() -> Iterator[None]:
    """Ends a run of `main` that would wait for ever (a stub that exited, a health loop with no
    way out) instead of hanging the suite."""
    if WINDOWS:
        yield
        return

    def expired(_signum: int, _frame: FrameType | None) -> None:
        raise MainHungError(f"voice_check.main did not return within {RUN_TIMEOUT_S} s")

    previous = signal.signal(signal.SIGALRM, expired)
    signal.alarm(RUN_TIMEOUT_S)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


# ---------------------------------------------------------------- models and recordings


@dataclass(frozen=True)
class Kokoro:
    """A Hugging Face cache (`cache`) and the two files of Kokoro's snapshot in it."""

    cache: Path
    model: Path
    mmproj: Path


def _kokoro_repo(cache: Path) -> Path:
    return cache / ("models--" + LOCAL_VOICE.model_id.replace("/", "--"))


def _refs_main(cache: Path, revision: str) -> None:
    """`refs/main` names `revision`, as the app's download writes it (before the files)."""
    refs = _kokoro_repo(cache) / "refs"
    refs.mkdir(parents=True, exist_ok=True)
    (refs / "main").write_text(revision, encoding="utf-8")


def _kokoro_cache(
    cache: Path,
    *,
    revision: str = KOKORO_REVISION,
    refs_main: bool = False,
    files: Sequence[str] = (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE),
) -> Kokoro:
    """Kokoro's repository in `cache` as Hugging Face lays it out: the files in `blobs/`, linked
    from `snapshots/<revision>/` (each revision's files differ). `refs_main`: `refs/main` names
    that revision, as after the app's own download; without it, as `hf_hub_download` leaves a
    pinned commit (the test models). Called again, it adds another snapshot."""
    repo = _kokoro_repo(cache)
    snapshot = repo / "snapshots" / revision
    snapshot.mkdir(parents=True)
    (repo / "blobs").mkdir(exist_ok=True)
    for name in files:
        content = f"a fake {name} at {revision}".encode()
        blob = repo / "blobs" / hashlib.sha256(content).hexdigest()
        blob.write_bytes(content)
        try:
            (snapshot / name).symlink_to(Path("..", "..", "blobs", blob.name))
        except OSError:  # Windows without the symlink privilege
            shutil.copyfile(blob, snapshot / name)
    if refs_main:
        _refs_main(cache, revision)
    return Kokoro(cache, snapshot / KOKORO_MODEL_FILE, snapshot / KOKORO_MMPROJ_FILE)


def _newer(folder: Path) -> None:
    """`folder` reads as changed an hour from now: the newest on disk."""
    later = time.time() + 3600
    os.utime(folder, (later, later))


def _wav(pcm: bytes, rate: int = OUTPUT_SAMPLE_RATE_HZ) -> bytes:
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(rate)
        wav.writeframes(pcm)
    return buffer.getvalue()


def _reference(folder: Path) -> dict[str, bytes]:
    """Reference recordings of the eight sentences, `01.wav` to `08.wav`, each different."""
    folder.mkdir(parents=True)
    files: dict[str, bytes] = {}
    for number in range(1, len(LISTENING_TEST) + 1):
        name = f"{number:02}.wav"
        files[name] = _wav(array.array("h", [number * 100] * (1000 * number)).tobytes())
        (folder / name).write_bytes(files[name])
    return files


# ---------------------------------------------------------------- running main


@dataclass(frozen=True)
class Run:
    code: int
    out: str
    err: str
    """What it wrote to stderr, and the message of a `SystemExit("...")`."""


def _main(argv: list[str], capsys: pytest.CaptureFixture[str]) -> Run:
    """`voice_check.main(argv)`, however it ends: a return, `SystemExit(code)`,
    `SystemExit("message")` or argparse's `parser.error`."""
    returned: str | int | None
    try:
        returned = voice_check.main(argv)
    except SystemExit as stop:
        returned = stop.code
    captured = capsys.readouterr()
    if isinstance(returned, str):
        return Run(1, captured.out, captured.err + returned)
    return Run(0 if returned is None else int(returned), captured.out, captured.err)


def _argv(engines: Path, models: Path, out: Path, reference: Path | None = None) -> list[str]:
    argv = ["--engines", str(engines), "--models", str(models), "--out", str(out)]
    if reference is not None:
        argv += ["--reference", str(reference)]
    return argv


def _values(argv: Sequence[str], *names: str) -> list[str]:
    """The values given to the option `names` (`--name value` or `--name=value`)."""
    values: list[str] = []
    for index, argument in enumerate(argv):
        for name in names:
            if argument == name and index + 1 < len(argv):
                values.append(argv[index + 1])
            elif argument.startswith(f"{name}="):
                values.append(argument.removeprefix(f"{name}="))
    return values


def _model_files(launch: Mapping[str, Any]) -> set[Path]:
    """The model files a launch names: `-m`/`--model` and `-mm`/`--mmproj` on its command line,
    or `model` and `mmproj` in its preset (router mode)."""
    named = _values(launch["argv"], "-m", "--model", "-mm", "--mmproj")
    preset: str | None = launch["preset"]
    for line in (preset or "").splitlines():
        key, sep, value = line.partition("=")
        if sep and key.strip() in ("m", "model", "mm", "mmproj"):
            named.append(value.strip())
    cwd = Path(launch["cwd"])
    return {(cwd / name).resolve() for name in named}


def _written(out: Path) -> list[str]:
    """The recordings and the page a run left in `out`."""
    return sorted(p.name for p in [*out.glob("*.wav"), out / "compare.html"] if p.exists())


# ---------------------------------------------------------------- reading the page


@dataclass
class Player:
    """An `<audio>` element, and the recording it plays (its `src`, or its first `<source>`)."""

    src: str | None = None


@dataclass
class Page:
    items: list[str | Player] = field(default_factory=list)
    """The visible text and the players, in document order (text between two players is one
    item)."""
    links: list[str] = field(default_factory=list)
    """Every `src` and `href` on the page."""

    @property
    def players(self) -> list[Player]:
        return [item for item in self.items if isinstance(item, Player)]


class _PageParser(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.page = Page()
        self._hidden = 0  # inside <script> or <style>: not on the page
        self._player: Player | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        values = dict(attrs)
        self.page.links += [values[name] or "" for name in ("src", "href") if name in values]
        if tag in ("script", "style"):
            self._hidden += 1
        elif tag == "audio":
            self._player = Player(values.get("src"))
            self.page.items.append(self._player)
        elif tag == "source" and self._player is not None and self._player.src is None:
            self._player.src = values.get("src")

    def handle_endtag(self, tag: str) -> None:
        if tag in ("script", "style"):
            self._hidden = max(0, self._hidden - 1)
        elif tag == "audio":
            self._player = None

    def handle_data(self, data: str) -> None:
        if self._hidden or not data.strip():
            return
        items = self.page.items
        if items and isinstance(items[-1], str):
            items[-1] += data
        else:
            items.append(data)


def _parse(html: str) -> Page:
    parser = _PageParser()
    parser.feed(html)
    parser.close()
    return parser.page


def _words(text: str) -> str:
    return " ".join(text.split())


def _rows(page: Page, sentences: Sequence[str]) -> list[list[str | None]]:
    """For each sentence, in order: the recordings of the players after its text and before the
    next sentence's."""
    texts = [(i, _words(item)) for i, item in enumerate(page.items) if isinstance(item, str)]
    starts: list[int] = []
    after = 0
    for sentence in sentences:
        found = next((i for i, text in texts if i >= after and _words(sentence) in text), None)
        assert found is not None, f"{sentence!r} is not on the page, after the sentence before it"
        starts.append(found)
        after = found + 1
    ends = [*starts[1:], len(page.items)]
    return [
        [item.src for item in page.items[start:end] if isinstance(item, Player)]
        for start, end in zip(starts, ends, strict=True)
    ]


def _file(src: str | None, page: Path) -> Path | None:
    """The file a link on the page at `page` leads to: a file next to it (a relative URL) or a
    `file:` URL; None for a `data:` URL. A link that leads nowhere fails the test."""
    assert src, "a player or link with no address"
    parts = urlsplit(src)
    if parts.scheme == "data":
        return None
    if parts.scheme == "file":
        path = Path(url2pathname(parts.path))
    elif not parts.scheme and not parts.netloc:
        path = page.parent / url2pathname(parts.path)
    else:
        pytest.fail(f"{src!r}: the page must work offline, from its own folder")
    assert path.is_file(), f"{src!r} on the page leads to {path}, which does not exist"
    return path


def _open(src: str | None, page: Path) -> bytes:
    """The bytes a link on the page at `page` leads to (see `_file`), a `data:` URL's included."""
    assert src, "a player or link with no address"
    path = _file(src, page)
    if path is None:
        header, _, data = src.partition(",")
        return base64.b64decode(data) if header.endswith(";base64") else unquote_to_bytes(data)
    return path.read_bytes()


# ---------------------------------------------------------------- the sentences


def test_the_eight_sentences_are_the_listening_tests() -> None:
    """The same eight sentences, in the same order, so the pinned build is heard against the
    listening test and its Speaches recordings."""
    assert list(voice_check.SENTENCES) == LISTENING_TEST


# ---------------------------------------------------------------- compare_html

GENERATED = [f"{number:02}.wav" for number in range(1, 9)]
REFERENCE = [f"../speaches%200.95/{number:02}.wav" for number in range(1, 9)]


def test_compare_html_lists_each_sentence_beside_its_recording_and_its_reference() -> None:
    """Eight pairs: each sentence's text, then its two players, the pinned build's recording
    and the reference's. The URLs are written as given (they are relative to the page)."""
    page = _parse(
        voice_check.compare_html(LISTENING_TEST, generated=GENERATED, reference=REFERENCE)
    )

    rows = _rows(page, LISTENING_TEST)
    assert [sorted(src or "" for src in row) for row in rows] == [
        sorted(pair) for pair in zip(GENERATED, REFERENCE, strict=True)
    ]
    assert len(page.players) == 16


def test_compare_html_without_a_reference_has_eight_players_and_no_broken_links() -> None:
    """No reference: one player per sentence, and nothing on the page links anywhere else (no
    empty, `None` or missing reference)."""
    page = _parse(voice_check.compare_html(LISTENING_TEST, generated=GENERATED))

    assert _rows(page, LISTENING_TEST) == [[src] for src in GENERATED]
    assert [player.src for player in page.players] == GENERATED
    assert set(page.links) <= set(GENERATED), page.links


def test_compare_html_escapes_the_sentences() -> None:
    """Text is text: markup, ampersands and quotes in a sentence show as written and break
    nothing around them (a stray `</audio>` included)."""
    sentences = [
        "Tom & Jerry say \"<b>hi</b>\" & 'bye'",
        "</audio><script>alert('x')</script>",
        "a < b > c &amp; d",
    ]
    generated = ["one.wav", "two.wav", "three.wav"]
    reference = ["ref/tom%20&%20jerry's/1.wav", "ref/2.wav", "ref/3.wav"]

    html = voice_check.compare_html(sentences, generated=generated, reference=reference)

    assert "<b>hi</b>" not in html
    assert "<script>alert('x')</script>" not in html
    page = _parse(html)
    rows = _rows(page, sentences)
    assert [sorted(src or "" for src in row) for row in rows] == [
        sorted(pair) for pair in zip(generated, reference, strict=True)
    ]
    assert len(page.players) == 6


# ---------------------------------------------------------------- the command: refusals


@pytest.mark.parametrize("case", ["no-engines-folder", "no-llama-server"])
def test_main_refuses_engines_without_llama_server(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], case: str
) -> None:
    """`just engines` fetches the pinned build into `.engines`: a folder that is not there, or
    that has no `llama/llama-server` (only whisper fetched), stops the check with a message that
    says what is missing."""
    engines = tmp_path / "engines"
    if case == "no-llama-server":
        (engines / "whisper").mkdir(parents=True)
        (engines / "whisper" / f"whisper-server{EXE}").write_bytes(b"not llama-server")
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"

    run = _main(_argv(engines, kokoro.cache, out), capsys)

    assert run.code != 0
    needle = str(engines) if case == "no-engines-folder" else "llama-server"
    assert needle in run.err, run.err
    assert _written(out) == []


@needs_stub
@pytest.mark.parametrize(
    ("case", "needles"),
    [
        pytest.param("no-models-folder", ("Kokoro", "{models}"), id="no-models-folder"),
        pytest.param("empty", ("Kokoro",), id="no-kokoro"),
        pytest.param("model-only", (KOKORO_MMPROJ_FILE,), id="no-mmproj"),
        pytest.param("mmproj-only", (KOKORO_MODEL_FILE,), id="no-model"),
    ],
)
def test_main_refuses_a_models_folder_without_kokoro(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    llama: Llama,
    case: str,
    needles: tuple[str, ...],
) -> None:
    """Kokoro speaks with both of its files. Without them the check stops before it starts
    llama-server, and says what is missing (it never downloads them)."""
    models = tmp_path / "models"
    if case == "empty":
        models.mkdir()
    elif case == "model-only":
        _kokoro_cache(models, files=[KOKORO_MODEL_FILE])
    elif case == "mmproj-only":
        _kokoro_cache(models, files=[KOKORO_MMPROJ_FILE])
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, models, out), capsys)

    assert run.code != 0
    assert any(needle.format(models=models) in run.err for needle in needles), run.err
    assert llama.launches == []
    assert _written(out) == []


@needs_stub
@pytest.mark.parametrize("case", ["no-reference-folder", "a-sentence-missing"])
def test_main_refuses_a_reference_without_the_eight_recordings(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama, case: str
) -> None:
    """`--reference` names a folder with `01.wav` to `08.wav`, one per sentence. Without one of
    them the page would hold a broken player: the check stops before it starts llama-server."""
    kokoro = _kokoro_cache(tmp_path / "models")
    reference = tmp_path / "speaches 0.95"
    if case == "a-sentence-missing":
        _reference(reference)
        (reference / "05.wav").unlink()
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, kokoro.cache, out, reference), capsys)

    assert run.code != 0
    needle = "05.wav" if case == "a-sentence-missing" else str(reference)
    assert needle in run.err, run.err
    assert llama.launches == []
    assert _written(out) == []


# ---------------------------------------------------------------- the command: a run


@needs_stub
@pytest.mark.parametrize(
    "refs_main",
    [
        pytest.param(False, id="test-models-cache"),
        pytest.param(True, id="app-models-folder"),
    ],
)
def test_main_runs_the_engines_llama_server_on_the_kokoro_in_the_models_folder(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama, refs_main: bool
) -> None:
    """One `llama-server`, the one under `--engines`, on Kokoro's two files from `--models`
    (nothing downloaded), stopped when the check is done."""
    kokoro = _kokoro_cache(tmp_path / "models", refs_main=refs_main)

    run = _main(_argv(llama.engines, kokoro.cache, tmp_path / "out"), capsys)

    assert run.code == 0, run.err
    [launch] = llama.launches
    assert _model_files(launch) == {kokoro.model.resolve(), kokoro.mmproj.resolve()}, launch
    downloads = {"-hf", "--hf-repo", "-hfr", "--hf-file", "-hff", "-mu", "--model-url"}
    assert not downloads & set(launch["argv"]), launch["argv"]
    if launch["preset"] is not None:  # router mode: Kokoro under the name requests use
        assert f"[{KOKORO_ALIAS}]" in launch["preset"], launch["preset"]
    assert _stopped(launch["pid"]), "llama-server is still running after the check"


@needs_stub
def test_main_takes_kokoro_from_the_snapshot_refs_main_names(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """A cache with two complete revisions of Kokoro: the one `refs/main` names is the one the
    app speaks with, even when the other is newer on disk."""
    models = tmp_path / "models"
    current = _kokoro_cache(models, revision=KOKORO_REVISION, refs_main=True)
    other = _kokoro_cache(models, revision=OTHER_REVISION)
    _newer(other.model.parent)

    run = _main(_argv(llama.engines, models, tmp_path / "out"), capsys)

    assert run.code == 0, run.err
    [launch] = llama.launches
    assert _model_files(launch) == {current.model.resolve(), current.mmproj.resolve()}, launch


@needs_stub
@pytest.mark.parametrize(
    "case",
    [
        "refs-main-names-an-unfinished-snapshot",
        "refs-main-names-a-missing-snapshot",
        "a-newer-unfinished-snapshot",
    ],
)
def test_main_takes_kokoro_from_the_snapshot_that_holds_both_files(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama, case: str
) -> None:
    """A download of another revision that has not finished (`refs/main` is written before the
    files), or a `refs/main` naming a snapshot that is gone: the check speaks with the revision
    whose two files are there, never with half of another."""
    models = tmp_path / "models"
    complete = _kokoro_cache(models, revision=KOKORO_REVISION)
    if case == "refs-main-names-a-missing-snapshot":
        _refs_main(models, OTHER_REVISION)
    else:
        unfinished = _kokoro_cache(
            models,
            revision=OTHER_REVISION,
            refs_main=case == "refs-main-names-an-unfinished-snapshot",
            files=[KOKORO_MODEL_FILE],
        )
        _newer(unfinished.model.parent)

    run = _main(_argv(llama.engines, models, tmp_path / "out"), capsys)

    assert run.code == 0, run.err
    [launch] = llama.launches
    assert _model_files(launch) == {complete.model.resolve(), complete.mmproj.resolve()}, launch


@needs_stub
def test_main_asks_for_each_sentence_as_the_api_does(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """One request per sentence, as the api's voice sends it in local mode: POST
    `/v1/audio/speech`, Kokoro by the router's name, the default voice, raw PCM streamed, and the
    app's default speed times the api's own `LOCAL_VOICE_SPEED_FACTOR` (so the check and the app
    cannot drift apart)."""
    kokoro = _kokoro_cache(tmp_path / "models")

    run = _main(_argv(llama.engines, kokoro.cache, tmp_path / "out"), capsys)

    assert run.code == 0, run.err
    requests = llama.speech_requests
    assert sorted(request["body"]["input"] for request in requests) == sorted(LISTENING_TEST)
    [key] = {launch["key"] for launch in llama.launches}
    for request in requests:
        assert (request["method"], request["path"]) == ("POST", SPEECH_ROUTE)
        if key:
            assert request["authorization"] == f"Bearer {key}"
        body = dict(request["body"])
        speed = body.pop("speed")
        assert speed == pytest.approx(APP_SPEED * speech_domain.LOCAL_VOICE_SPEED_FACTOR)
        assert body == {
            "model": KOKORO_ALIAS,
            "voice": APP_VOICE,
            "input": body["input"],
            "response_format": "pcm",
            "stream_format": "audio",
        }


@needs_stub
def test_main_scales_the_default_speed_by_the_calibrated_factor(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    llama: Llama,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The factor is applied, and it is the api's: with it at 1.25 (on the api's module, and on
    `voice_check.LOCAL_VOICE_SPEED_FACTOR` when the script holds it under that name), every
    request asks for the default speed times 1.25."""
    monkeypatch.setattr(speech_domain, "LOCAL_VOICE_SPEED_FACTOR", 1.25)
    monkeypatch.setattr(voice_check, "LOCAL_VOICE_SPEED_FACTOR", 1.25, raising=False)
    kokoro = _kokoro_cache(tmp_path / "models")

    run = _main(_argv(llama.engines, kokoro.cache, tmp_path / "out"), capsys)

    assert run.code == 0, run.err
    speeds = [request["body"]["speed"] for request in llama.speech_requests]
    assert speeds == [pytest.approx(APP_SPEED * 1.25)] * len(LISTENING_TEST)


@needs_stub
def test_main_writes_each_sentence_as_a_wav_and_reports_the_total_length(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """`<out>/01.wav` to `08.wav`, one per sentence in order: the PCM llama-server streamed, as
    mono 16-bit WAV at Kokoro's 24 kHz. The run reports their total length in seconds, read from
    the WAV headers (the number the calibration compares with Speaches' 40.3 s)."""
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "listening" / "pinned build"  # not there yet

    run = _main(_argv(llama.engines, kokoro.cache, out), capsys)

    assert run.code == 0, run.err
    spoken = llama.spoken()
    total = 0.0
    for number, sentence in enumerate(LISTENING_TEST, start=1):
        with wave.open(str(out / f"{number:02}.wav"), "rb") as wav:
            channels, width, rate = wav.getnchannels(), wav.getsampwidth(), wav.getframerate()
            frames = wav.readframes(wav.getnframes())
            total += wav.getnframes() / rate
        assert (channels, width, rate) == (1, 2, OUTPUT_SAMPLE_RATE_HZ), sentence
        assert frames == spoken[sentence], sentence
    assert total == pytest.approx(700 * SAMPLES_PER_CHAR / OUTPUT_SAMPLE_RATE_HZ)  # 7.29 s
    reported = [
        float(number)
        for number in re.findall(r"(\d+(?:\.\d+)?)\s*s\b", run.out + run.err)
        if abs(float(number) - total) <= 0.051
    ]
    assert reported, f"no total of {total:.2f} s in:\n{run.out}{run.err}"


@needs_stub
def test_main_writes_a_page_with_each_sentence_beside_its_reference(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """`<out>/compare.html`: each sentence, its recording, and the reference recording of the
    same sentence from `--reference` (its `NN.wav`), each player leading to that very file
    (linked or copied), from a folder whose name has a space."""
    kokoro = _kokoro_cache(tmp_path / "models")
    reference = _reference(tmp_path / "speaches 0.95")
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, kokoro.cache, out, tmp_path / "speaches 0.95"), capsys)

    assert run.code == 0, run.err
    page_file = out / "compare.html"
    page = _parse(page_file.read_text(encoding="utf-8"))
    for number, row in enumerate(_rows(page, LISTENING_TEST), start=1):
        name = f"{number:02}.wav"
        heard = sorted(_open(src, page_file) for src in row)
        assert heard == sorted([(out / name).read_bytes(), reference[name]]), name
    for link in page.links:
        _open(link, page_file)


@needs_stub
def test_main_writes_a_page_of_eight_players_without_a_reference(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """Without `--reference`: eight players, each sentence's own recording, and every link on
    the page leads to a file."""
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, kokoro.cache, out), capsys)

    assert run.code == 0, run.err
    page_file = out / "compare.html"
    page = _parse(page_file.read_text(encoding="utf-8"))
    assert len(page.players) == len(LISTENING_TEST)
    for number, row in enumerate(_rows(page, LISTENING_TEST), start=1):
        assert [_open(src, page_file) for src in row] == [(out / f"{number:02}.wav").read_bytes()]
    for link in page.links:
        _open(link, page_file)


# ---------------------------------------------------------------- the command: a second check


@needs_stub
def test_main_replaces_the_recordings_and_page_of_an_earlier_check(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """An `--out` that holds an earlier check (another build): its eight recordings and its page
    are replaced by this build's."""
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"
    _reference(out)  # an earlier check's 01.wav to 08.wav
    (out / "compare.html").write_text("<p>an earlier check</p>", encoding="utf-8")

    run = _main(_argv(llama.engines, kokoro.cache, out), capsys)

    assert run.code == 0, run.err
    spoken = llama.spoken()
    for number, sentence in enumerate(LISTENING_TEST, start=1):
        with wave.open(str(out / f"{number:02}.wav"), "rb") as wav:
            assert wav.readframes(wav.getnframes()) == spoken[sentence], sentence
    page_file = out / "compare.html"
    page = _parse(page_file.read_text(encoding="utf-8"))
    for number, row in enumerate(_rows(page, LISTENING_TEST), start=1):
        assert [_open(src, page_file) for src in row] == [(out / f"{number:02}.wav").read_bytes()]


@needs_stub
def test_main_compares_with_the_earlier_check_in_its_own_out_folder(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """`--reference` and `--out` the same folder, which holds an earlier check (the recordings
    share their names, so an earlier `--out` is a reference): the page plays each earlier
    recording beside the new one, so neither the comparison nor the earlier recordings are
    lost. Refusing before llama-server starts, with them untouched, would do too."""
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"
    earlier = _reference(out)

    run = _main(_argv(llama.engines, kokoro.cache, out, reference=out), capsys)

    if run.code != 0:
        assert llama.launches == [], "it refused after starting llama-server"
        assert {name: (out / name).read_bytes() for name in earlier} == earlier
        return
    page_file = out / "compare.html"
    page = _parse(page_file.read_text(encoding="utf-8"))
    for number, row in enumerate(_rows(page, LISTENING_TEST), start=1):
        name = f"{number:02}.wav"
        heard = sorted(_open(src, page_file) for src in row)
        assert heard == sorted([(out / name).read_bytes(), earlier[name]]), name


@needs_stub
def test_main_compares_again_with_the_reference_its_page_plays(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """A second check compared with the reference recordings the first one's page plays (where
    the page keeps them: copied under `--out`, or linked): the same comparison, from them."""
    kokoro = _kokoro_cache(tmp_path / "models")
    reference = _reference(tmp_path / "speaches 0.95")
    out = tmp_path / "out"
    first = _main(_argv(llama.engines, kokoro.cache, out, tmp_path / "speaches 0.95"), capsys)
    assert first.code == 0, first.err
    page_file = out / "compare.html"
    played = {
        path.parent
        for row in _rows(_parse(page_file.read_text(encoding="utf-8")), LISTENING_TEST)
        for src in row
        if (path := _file(src, page_file)) is not None and path.parent.resolve() != out.resolve()
    }
    assert len(played) <= 1, played
    kept = played.pop() if played else tmp_path / "speaches 0.95"  # none: the page embeds them

    run = _main(_argv(llama.engines, kokoro.cache, out, kept), capsys)

    assert run.code == 0, run.err
    page = _parse(page_file.read_text(encoding="utf-8"))
    for number, row in enumerate(_rows(page, LISTENING_TEST), start=1):
        name = f"{number:02}.wav"
        heard = sorted(_open(src, page_file) for src in row)
        assert heard == sorted([(out / name).read_bytes(), reference[name]]), name


# ---------------------------------------------------------------- the command: failures


@needs_stub
def test_main_stops_when_llama_server_exits_at_start(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """A build that cannot start (missing libraries, a wrong platform) ends the check with a
    message instead of a wait for ever, and leaves no page."""
    llama.configure(exit_at_start=3)
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, kokoro.cache, out), capsys)

    assert run.code != 0
    assert "llama-server" in run.err, run.err
    assert llama.launches
    assert not (out / "compare.html").exists()


@needs_stub
def test_main_stops_llama_server_when_speech_fails(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """A speech request that fails ends the check with llama-server's status, stops the server,
    and leaves no page with missing recordings."""
    llama.configure(speech_status=500)
    kokoro = _kokoro_cache(tmp_path / "models")
    out = tmp_path / "out"

    run = _main(_argv(llama.engines, kokoro.cache, out), capsys)

    assert run.code != 0
    assert "500" in run.err, run.err
    [launch] = llama.launches
    assert _stopped(launch["pid"]), "llama-server is still running after the check failed"
    assert not (out / "compare.html").exists()


@needs_stub
def test_main_says_why_llama_server_did_not_start(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], llama: Llama
) -> None:
    """When the build does not start (a missing library, no Vulkan, a bad model file), what
    llama-server said is the only clue: the message shows its last words, or names a log file
    that holds them, as the engine tests do."""
    llama.configure(exit_at_start=3)
    kokoro = _kokoro_cache(tmp_path / "models")

    run = _main(_argv(llama.engines, kokoro.cache, tmp_path / "out"), capsys)

    assert run.code != 0
    last_words = "stub llama-server: told to fail at start"
    logs = [Path(p) for p in re.findall(r"(/[^\s'\"]+)", run.err) if Path(p).is_file()]
    in_a_log = any(last_words in log.read_text(encoding="utf-8", errors="replace") for log in logs)
    assert last_words in run.err or in_a_log, run.err


@needs_stub
@pytest.mark.parametrize(
    "stop",
    [
        pytest.param(signal.SIGINT, id="ctrl-c"),
        pytest.param(signal.SIGTERM, id="terminated"),
    ],
)
def test_a_check_stopped_mid_speech_leaves_no_llama_server_running(
    tmp_path: Path, llama: Llama, stop: signal.Signals
) -> None:
    """Stopped while llama-server speaks: by Ctrl-C (here sent to the script alone; a terminal
    also sends it to llama-server), or ended by `kill` or `timeout`. The script ends and so
    does llama-server, which would otherwise hold Kokoro in memory with nothing to stop it.
    (The app's launcher gives each engine a death signal, `PR_SET_PDEATHSIG`.)"""
    llama.configure(speech_delay_s=30)
    kokoro = _kokoro_cache(tmp_path / "models")
    argv = _argv(llama.engines, kokoro.cache, tmp_path / "out")
    check = subprocess.Popen(  # noqa: S603 (this interpreter, the script under test)
        [sys.executable, str(SCRIPT), *argv],
        cwd=REPO,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    try:
        deadline = time.monotonic() + 30
        while not llama.speech_requests:
            assert check.poll() is None, check.communicate()[0].decode(errors="replace")
            assert time.monotonic() < deadline, "the check never asked for speech"
            time.sleep(0.05)
        check.send_signal(stop)
        output, _ = check.communicate(timeout=30)
    finally:
        if check.poll() is None:
            check.kill()
            check.communicate()

    assert check.returncode != 0, output.decode(errors="replace")
    [launch] = llama.launches
    assert _stopped(launch["pid"]), f"llama-server outlived a check stopped by {stop.name}"
