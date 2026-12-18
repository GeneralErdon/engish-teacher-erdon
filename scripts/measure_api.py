"""How long each api takes to start, the memory it holds, and the two latencies of a spoken turn,
for apis given side by side, against the same fake model servers (`just measure`).

    uv run scripts/measure_api.py --api NAME=COMMAND [--api ...] [--baseline FILE.json ...]
        [--rounds 3] [--starts 10] [--turns 20] [--out DIR]

The apis take turns in rounds (A, B, A, B, ...); in each round every api has `--starts / --rounds`
measured starts and one conversation of `--turns` typed turns, the first of which is a warm-up.
Each api keeps one database, made by a start that is not measured, so a measured start only
reopens it. Each api's samples go to `DIR/NAME.json`; a Markdown table, one column per api and per
`--baseline` (an earlier run's JSON), is printed on stdout.

The fakes answer only what `apps/desktop/e2e/wiremock.ts`'s stubs answer for a spoken
conversation, and record when each request arrives on this process's clock
(`time.perf_counter_ns()`), which the turns are timed on too:
- `to_first_token_request_ms`: from sending `input.text` to the fake chat receiving the
  conversation's request;
- `sentence_to_first_audio_ms`: from the fake chat flushing the chunk that ends the reply's first
  sentence to the first binary frame on the socket.

Linux only (memory is read from `/proc/<pid>/status`). Standard library only, so it runs from any
checkout, a worktree of an older commit included.
"""

import argparse
import base64
import contextlib
import http.client
import json
import math
import os
import platform
import queue
import re
import secrets
import shlex
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Mapping, Sequence
from dataclasses import asdict, dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import IO, Any, Literal, Self
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parent.parent
WIREMOCK = ROOT / "apps/desktop/e2e/wiremock.ts"

# stack.ts's model servers, under the fakes' URL, and the environment's chat model.
CHAT_ROOT = "/env/v1"
CHAT_MODEL = "env-model"
MODEL_SERVERS = {
    "VT_LLM_BASE_URL": CHAT_ROOT,
    "VT_STT_BASE_URL": "/stt/v1",
    "VT_TTS_BASE_URL": "/tts/v1",
    "VT_STT_GPU_BASE_URL": "/stt-gpu/v1",
    "VT_PRON_BASE_URL": "/pron",
}
# The model lists name the chat's and the api's speech defaults (services/api/src/config.rs),
# so a session finds every model it asks for installed.
LISTED_MODELS = (
    CHAT_MODEL,
    "Systran/faster-distil-whisper-small.en",
    "speaches-ai/Kokoro-82M-v1.0-ONNX",
)

# The reply, as the chat streams it: a chunk every CHUNK_GAP_S. The api cuts a sentence at
# terminal punctuation followed by white space, so the space travels with its full stop.
REPLY = (
    "That sounds ",
    "lovely. ",
    "What did you ",
    "see there? ",
    "I hope the weather ",
    "was kind.",
)
CHUNK_GAP_S = 0.020
SENTENCE_END = re.compile(r"[.!?]+\s")
# The chunk after which the api can speak the first sentence.
FIRST_SENTENCE_ENDS = next(
    index for index in range(len(REPLY)) if SENTENCE_END.search("".join(REPLY[: index + 1]))
)

# The voice: 0.5 s of PCM16 at 24 kHz (a quiet 220 Hz tone), in four chunks sent at once.
SAMPLE_RATE = 24_000
SPEECH_CHUNKS = 4
_TONE = b"".join(
    round(1000 * math.sin(2 * math.pi * 220 * n / SAMPLE_RATE)).to_bytes(2, "little", signed=True)
    for n in range(SAMPLE_RATE // 2)
)
SPEECH = tuple(
    _TONE[i : i + len(_TONE) // SPEECH_CHUNKS]
    for i in range(0, len(_TONE), len(_TONE) // SPEECH_CHUNKS)
)

# What the learner types, turn after turn.
LEARNER = (
    "I went to the park yesterday.",
    "My sister and me cooked dinner on Sunday.",
    "I have been learning English for two years.",
    "Tomorrow I will visit my grandmother.",
)

START_TIMEOUT_S = 60.0
HEALTH_POLL_S = 0.010
IDLE_AFTER_S = 10.0
RSS_EVERY_S = 0.050
EVENT_TIMEOUT_S = 30.0
STOP_TIMEOUT_S = 30.0
NAME = re.compile(r"[\w.-]+")

Kind = Literal["warm-up", "start", "conversation"]


def _prompt_phrases() -> dict[str, str]:
    """`PROMPT_PHRASE` of `wiremock.ts`: each prompt's name and the phrase that tells it apart."""
    source = WIREMOCK.read_text(encoding="utf-8")
    block = re.search(r"PROMPT_PHRASE: Record<Prompt, string> = \{\n(.*?)\n\}", source, re.DOTALL)
    if block is None:
        raise RuntimeError(f"no PROMPT_PHRASE in {WIREMOCK}")
    return dict(re.findall(r"^\s*(\w+): '([^']+)',$", block.group(1), re.MULTILINE))


# The chats of a spoken conversation, the more specific phrase first.
PROMPTS = tuple(
    (name, phrase)
    for name, phrase in _prompt_phrases().items()
    if name in ("corrections", "conversation")
)
PROMPTS = tuple(sorted(PROMPTS, key=lambda prompt: prompt[0] != "corrections"))


# ---------------------------------------------------------------- figures


@dataclass(frozen=True)
class Summary:
    median: float
    q1: float
    q3: float
    low: float
    high: float
    n: int


def summary(values: Sequence[float]) -> Summary:
    """The median, the inclusive quartiles and the range; one value is all of them."""
    if not values:
        raise ValueError("no samples to sum up")
    ordered = sorted(values)
    if len(ordered) == 1:
        q1 = q3 = ordered[0]
    else:
        q1, _, q3 = statistics.quantiles(ordered, n=4, method="inclusive")
    return Summary(statistics.median(ordered), q1, q3, ordered[0], ordered[-1], len(ordered))


@dataclass(frozen=True)
class Results:
    """One api's samples, pooled over the rounds, and the machine they were taken on."""

    start_s: list[float]
    idle_rss_kib: list[int]
    conversation_peak_rss_kib: list[int]
    conversation_hwm_kib: list[int]
    to_first_token_request_ms: list[float]
    sentence_to_first_audio_ms: list[float]
    machine: dict[str, Any]


# Each row of the table: its label, the samples, and the factor to the unit shown.
ROWS = (
    ("start (ms)", "start_s", 1000.0),
    ("idle RSS (MiB)", "idle_rss_kib", 1 / 1024),
    ("conversation peak RSS (MiB)", "conversation_peak_rss_kib", 1 / 1024),
    ("conversation high-water mark (MiB)", "conversation_hwm_kib", 1 / 1024),
    ("input.text to the chat request (ms)", "to_first_token_request_ms", 1.0),
    ("first sentence to first audio (ms)", "sentence_to_first_audio_ms", 1.0),
)


def _cell(values: Sequence[float], factor: float) -> str:
    if not values:
        return "-"
    figures = summary([value * factor for value in values])
    return f"{figures.median:.1f} ({figures.q1:.1f}-{figures.q3:.1f}), n={figures.n}"


def markdown(results: Mapping[str, Results]) -> str:
    """A table, one column per api in the order given: each cell is the median, then the first
    and third quartiles, then the number of samples."""
    lines = [
        f"| measure | {' | '.join(results)} |",
        f"| --- |{' ---: |' * len(results)}",
    ]
    for label, name, factor in ROWS:
        cells = (_cell(getattr(result, name), factor) for result in results.values())
        lines.append(f"| {label} | {' | '.join(cells)} |")
    return "\n".join(lines)


def rss_kib(status: str) -> tuple[int, int]:
    """`VmRSS` and `VmHWM`, in KiB, from a `/proc/<pid>/status` text."""
    fields = dict(line.split(":", 1) for line in status.splitlines() if ":" in line)
    return int(fields["VmRSS"].split()[0]), int(fields["VmHWM"].split()[0])


def _rss_of(pid: int) -> tuple[int, int]:
    return rss_kib(Path(f"/proc/{pid}/status").read_text(encoding="utf-8"))


# ---------------------------------------------------------------- the fake model servers


def _chat_text(body: Mapping[str, Any]) -> tuple[str, str]:
    """Every message's text, and the last user message's."""
    texts: list[str] = []
    user = ""
    for message in body.get("messages") or []:
        content = message.get("content")
        parts = content if isinstance(content, list) else [{"text": content}]
        text = " ".join(str(part.get("text") or "") for part in parts if isinstance(part, dict))
        texts.append(text)
        if message.get("role") == "user":
            user = text
    return "\n".join(texts), user


def _chunk_event(delta: Mapping[str, str], finish: str | None = None) -> bytes:
    chunk = {
        "id": "chatcmpl-measure",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": CHAT_MODEL,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }
    return f"data: {json.dumps(chunk)}\n\n".encode()


class _FakeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # Every chunk leaves when it is written, not when the previous one is acknowledged.
    disable_nagle_algorithm = True
    server: FakeProviders

    def log_message(self, format: str, *args: Any) -> None:
        """Quiet: only what nothing answers is reported."""

    def do_GET(self) -> None:
        arrived = time.perf_counter_ns()
        if urlsplit(self.path).path.endswith("/models"):
            self.server.record("models", arrived)
            listed = [
                {"id": model, "object": "model", "owned_by": "measure"} for model in LISTED_MODELS
            ]
            self._json({"object": "list", "data": listed})
        else:
            self._nothing()

    def do_POST(self) -> None:
        arrived = time.perf_counter_ns()
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        path = urlsplit(self.path).path
        if path.endswith("/audio/speech"):
            self.server.record("speech", arrived)
            self._speech()
        elif path == f"{CHAT_ROOT}/chat/completions":
            request = json.loads(body or b"{}")
            text, user = _chat_text(request)
            prompt = next((name for name, phrase in PROMPTS if phrase in text), None)
            if prompt is None:
                self._nothing()
                return
            self.server.record(prompt, arrived)
            if prompt == "corrections":
                answer = json.dumps({"corrected": user, "items": []})
                self._chat([answer], stream=bool(request.get("stream")), paced=False)
            else:
                self._chat(list(REPLY), stream=bool(request.get("stream")), paced=True)
        else:
            self._nothing()

    def _json(self, value: object) -> None:
        payload = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _nothing(self) -> None:
        print(f"fake providers: no answer for {self.command} {self.path}", file=sys.stderr)
        payload = b'{"error": {"message": "not faked"}}'
        self.send_response(404)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _write_chunk(self, data: bytes) -> None:
        self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
        self.wfile.flush()

    def _chat(self, pieces: list[str], *, stream: bool, paced: bool) -> None:
        if not stream:
            message = {"role": "assistant", "content": "".join(pieces)}
            self._json(
                {
                    "object": "chat.completion",
                    "model": CHAT_MODEL,
                    "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
                }
            )
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        self._write_chunk(_chunk_event({"role": "assistant", "content": ""}))
        for index, piece in enumerate(pieces):
            if paced and index:
                time.sleep(CHUNK_GAP_S)
            self._write_chunk(_chunk_event({"content": piece}))
            if paced and index == FIRST_SENTENCE_ENDS:
                self.server.record("first_sentence")
        self._write_chunk(_chunk_event({}, finish="stop"))
        self._write_chunk(b"data: [DONE]\n\n")
        self.wfile.write(b"0\r\n\r\n")

    def _speech(self) -> None:
        self.send_response(200)
        self.send_header("Content-Type", "audio/pcm")
        self.send_header("Content-Length", str(sum(map(len, SPEECH))))
        self.end_headers()
        for chunk in SPEECH:
            self.wfile.write(chunk)


class FakeProviders(ThreadingHTTPServer):
    """The model servers of a spoken conversation, on 127.0.0.1, serving on a thread of their own
    while entered. `events`: each request's name on arrival (`models`, `speech`, or the chat's
    prompt: `conversation`, `corrections`), and `first_sentence`, with `perf_counter_ns()`."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _FakeHandler)
        self.url = f"http://127.0.0.1:{self.server_port}"
        self.events: list[tuple[str, int]] = []
        self._serving = threading.Thread(target=self.serve_forever, name="fakes", daemon=True)

    def record(self, name: str, at: int | None = None) -> None:
        self.events.append((name, time.perf_counter_ns() if at is None else at))

    def __enter__(self) -> Self:
        self._serving.start()
        return self

    def __exit__(self, *args: object) -> None:
        self.shutdown()
        self.server_close()
        self._serving.join()


def harness_floor_ms(tries: int = 200) -> Summary:
    """The harness's own resolution: from a thread flushing a chunk to a client socket in this
    process reading it, as the fakes flush and the turns read."""
    with socket.create_server(("127.0.0.1", 0)) as listener:
        client = socket.create_connection(listener.getsockname()[:2])
        server, _ = listener.accept()
        with client, server:
            for end in (client, server):
                end.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            asked: queue.Queue[bool] = queue.Queue()
            flushed: queue.Queue[int] = queue.Queue()

            def write() -> None:
                while asked.get():
                    server.sendall(b"x")
                    flushed.put(time.perf_counter_ns())

            writer = threading.Thread(target=write, name="floor", daemon=True)
            writer.start()
            delays: list[float] = []
            for _ in range(tries):
                asked.put(True)
                client.recv(1)
                read = time.perf_counter_ns()
                delays.append((read - flushed.get()) / 1e6)
            asked.put(False)
            writer.join()
    return summary(delays)


# ---------------------------------------------------------------- the schedule and the apis


@dataclass(frozen=True)
class Step:
    api: str
    kind: Kind
    work_dir: Path


def schedule(apis: Sequence[str], *, rounds: int, starts: int, work_root: Path) -> list[Step]:
    """Every start and conversation of a run, in order: the apis take turns round after round,
    each api's first round preceded by its warm-up, `starts` spread as evenly as they go."""
    steps: list[Step] = []
    for round_ in range(rounds):
        measured = starts // rounds + (round_ < starts % rounds)
        for api in apis:
            work_dir = work_root / api
            if round_ == 0:
                steps.append(Step(api, "warm-up", work_dir))
            steps.extend(Step(api, "start", work_dir) for _ in range(measured))
            steps.append(Step(api, "conversation", work_dir))
    return steps


def api_environment(
    *, port: int, work_dir: Path, fakes_url: str, inherited: Mapping[str, str]
) -> dict[str, str]:
    """stack.ts's environment, every model server at the fakes, none of the caller's `VT_*`. No
    `VT_SECRET_KEY`: the warm-up writes the master key to its file and every start reads it."""
    env = {name: value for name, value in inherited.items() if not name.startswith("VT_")}
    env |= {
        "VT_HOST": "127.0.0.1",
        "VT_PORT": str(port),
        "VT_DATABASE_URL": f"sqlite:///{work_dir / 'api.db'}",
        "VT_SECRET_KEY_FILE": str(work_dir / "secret.key"),
        # Never the developer's keyring.
        "VT_KEYRING": "false",
        "VT_NOTES_DIR": str(work_dir / "notes"),
        "VT_LOG_LEVEL": "INFO",
        "VT_LLM_PROVIDER": "openai_compatible",
        "VT_LLM_MODEL": CHAT_MODEL,
    }
    env |= {name: f"{fakes_url}{path}" for name, path in MODEL_SERVERS.items()}
    return env


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
        return port


class _Api:
    """An api started on its folder (its working directory, so no `.env` of the caller's is
    read), until stopped. `start_s`: from the spawn to the first 200 on `/healthz`."""

    def __init__(
        self, name: str, command: Sequence[str], step: Step, fakes_url: str, log: IO[bytes]
    ):
        self.name = name
        self.port = _free_port()
        step.work_dir.mkdir(parents=True, exist_ok=True)
        env = api_environment(
            port=self.port, work_dir=step.work_dir, fakes_url=fakes_url, inherited=os.environ
        )
        spawned = time.perf_counter()
        self.process = subprocess.Popen(  # noqa: S603 (the command the developer gave)
            command, env=env, cwd=step.work_dir, stdin=subprocess.DEVNULL, stdout=log, stderr=log
        )
        try:
            self.start_s = self._healthy(spawned)
        except BaseException:
            self.stop()
            raise

    def _healthy(self, spawned: float) -> float:
        while True:
            if (code := self.process.poll()) is not None:
                raise RuntimeError(f"{self.name} exited ({code}) before /healthz answered")
            connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=1)
            try:
                connection.request("GET", "/healthz")
                if connection.getresponse().status == 200:
                    return time.perf_counter() - spawned
            except OSError:
                pass
            finally:
                connection.close()
            if time.perf_counter() - spawned > START_TIMEOUT_S:
                raise RuntimeError(f"{self.name} did not answer /healthz in {START_TIMEOUT_S} s")
            time.sleep(HEALTH_POLL_S)

    def stop(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(STOP_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()


# ---------------------------------------------------------------- the conversation


class _WebSocket:
    """Just enough of a WebSocket client (RFC 6455) for a session: JSON out, frames in, each
    frame's arrival on `perf_counter_ns()` when its header is read."""

    def __init__(self, port: int, path: str) -> None:
        self._socket = socket.create_connection(("127.0.0.1", port), timeout=EVENT_TIMEOUT_S)
        self._socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        self._socket.sendall(
            f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n".encode()
        )
        self._reader = self._socket.makefile("rb")
        status = self._reader.readline()
        if b" 101 " not in status:
            raise RuntimeError(f"the session was refused: {status.decode(errors='replace')!r}")
        while self._reader.readline() not in (b"\r\n", b""):
            pass

    def _read(self, size: int) -> bytes:
        data = self._reader.read(size)
        if len(data) < size:
            raise ConnectionError("the api closed the session")
        return data

    def _send(self, opcode: int, payload: bytes) -> None:
        mask = secrets.token_bytes(4)
        size = len(payload)
        if size < 126:
            length = bytes([0x80 | size])
        elif size < 1 << 16:
            length = bytes([0x80 | 126]) + size.to_bytes(2)
        else:
            length = bytes([0x80 | 127]) + size.to_bytes(8)
        masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
        self._socket.sendall(bytes([0x80 | opcode]) + length + mask + masked)

    def send(self, event: Mapping[str, object]) -> None:
        self._send(0x1, json.dumps(event).encode())

    def receive(self) -> tuple[int, bytes, int]:
        """The next text (1) or binary (2) message, and when its first frame arrived."""
        opcode, parts, first = 0, b"", 0
        while True:
            head = self._read(2)
            at = time.perf_counter_ns()
            size = head[1] & 0x7F
            if size >= 126:
                size = int.from_bytes(self._read(2 if size == 126 else 8))
            if head[1] & 0x80:
                self._read(4)  # servers send no mask; skipped if one does
            payload = self._read(size)
            code = head[0] & 0x0F
            if code == 0x8:
                raise ConnectionError("the api closed the session")
            if code == 0x9:
                self._send(0xA, payload)
                continue
            if code == 0xA:
                continue
            if code:
                opcode, parts, first = code, b"", at
            parts += payload
            if head[0] & 0x80:
                return opcode, parts, first

    def close(self) -> None:
        with contextlib.suppress(OSError):
            self._send(0x8, (1000).to_bytes(2))
        self._reader.close()
        self._socket.close()


class _Sampler:
    """The api's resident memory every RSS_EVERY_S, while entered; `peak` is the most seen."""

    def __init__(self, pid: int) -> None:
        self.pid = pid
        self.peak = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._sample, name="rss", daemon=True)

    def _sample(self) -> None:
        while True:
            self.peak = max(self.peak, _rss_of(self.pid)[0])
            if self._stop.wait(RSS_EVERY_S):
                return

    def __enter__(self) -> Self:
        self._thread.start()
        return self

    def __exit__(self, *args: object) -> None:
        self._stop.set()
        self._thread.join()


def _turn(session: _WebSocket, fakes: FakeProviders, text: str) -> tuple[float, float]:
    """One typed turn, until the reply's text, its audio and the correction are all in: the
    turn's two latencies, in ms."""
    mark = len(fakes.events)
    sent = time.perf_counter_ns()
    session.send({"type": "input.text", "v": 1, "text": text})
    awaited = {"assistant.text.done", "assistant.audio.done", "correction"}
    first_audio: int | None = None
    while awaited:
        opcode, payload, at = session.receive()
        if opcode == 0x2:
            first_audio = first_audio or at
            continue
        event = json.loads(payload)
        if event["type"] == "error":
            raise RuntimeError(f"the api's error in a turn: {event.get('message')}")
        awaited.discard(event["type"])
    events = fakes.events[mark:]
    asked = next(at for name, at in events if name == "conversation")
    first_sentence = next(at for name, at in events if name == "first_sentence")
    if first_audio is None:
        raise RuntimeError("the turn had no audio")
    return (asked - sent) / 1e6, (first_audio - first_sentence) / 1e6


def _conversation(api: _Api, fakes: FakeProviders, turns: int) -> tuple[list[float], list[float]]:
    session = _WebSocket(api.port, "/ws/session")
    try:
        session.send({"type": "session.start", "v": 1, "topic": None, "speak": True})
        while True:
            opcode, payload, _ = session.receive()
            event = json.loads(payload) if opcode == 0x1 else {}
            if event.get("type") == "session.ready":
                break
            if event.get("type") == "error":
                print(f"{api.name} at the session's start: {event.get('message')}", file=sys.stderr)
        to_request: list[float] = []
        to_audio: list[float] = []
        for index in range(turns):
            request_ms, audio_ms = _turn(session, fakes, LEARNER[index % len(LEARNER)])
            if index:  # the first turn warms the connections up
                to_request.append(request_ms)
                to_audio.append(audio_ms)
        session.send({"type": "session.end", "v": 1})
        return to_request, to_audio
    finally:
        session.close()


# ---------------------------------------------------------------- the run


@dataclass
class _Samples:
    start_s: list[float] = field(default_factory=list)
    idle_rss_kib: list[int] = field(default_factory=list)
    conversation_peak_rss_kib: list[int] = field(default_factory=list)
    conversation_hwm_kib: list[int] = field(default_factory=list)
    to_first_token_request_ms: list[float] = field(default_factory=list)
    sentence_to_first_audio_ms: list[float] = field(default_factory=list)


def _output(*command: str) -> str | None:
    try:
        done = subprocess.run(  # noqa: S603 (fixed commands)
            command, cwd=ROOT, capture_output=True, text=True, check=True, timeout=30
        )
    except OSError, subprocess.SubprocessError:
        return None
    return done.stdout.strip()


def _read(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8").strip()
    except OSError:
        return None


def _cpu_model() -> str | None:
    for line in (_read(Path("/proc/cpuinfo")) or "").splitlines():
        name, _, value = line.partition(":")
        if name.strip() == "model name":
            return value.strip()
    return None


def _on_ac() -> bool | None:
    """Whether a mains supply is online; None on a machine with none."""
    supplies = Path("/sys/class/power_supply").glob("*")
    mains = [_read(s / "online") == "1" for s in supplies if _read(s / "type") == "Mains"]
    return any(mains) if mains else None


def machine() -> dict[str, Any]:
    return {
        "cpu": _cpu_model(),
        "threads": os.cpu_count(),
        "kernel": platform.release(),
        "rustc": _output("rustc", "-V"),
        "python": platform.python_version(),
        "commit": _output("git", "rev-parse", "HEAD"),
        "uncommitted_changes": bool(_output("git", "status", "--porcelain")),
        "power_profile": _output("powerprofilesctl", "get"),
        "on_ac": _on_ac(),
        "governor": _read(Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")),
    }


def measure(
    apis: Mapping[str, Sequence[str]],
    *,
    rounds: int,
    starts: int,
    turns: int,
    work_root: Path,
    logs: Path,
) -> dict[str, Results]:
    about = machine() | {"loadavg_before": _read(Path("/proc/loadavg"))}
    about["harness_floor_ms"] = asdict(harness_floor_ms())
    samples = {name: _Samples() for name in apis}
    logs.mkdir(parents=True, exist_ok=True)
    steps = schedule(list(apis), rounds=rounds, starts=starts, work_root=work_root)
    with FakeProviders() as fakes:
        for number, step in enumerate(steps, 1):
            print(f"[{number}/{len(steps)}] {step.api}: {step.kind}", file=sys.stderr)
            taken = samples[step.api]
            with (logs / f"{step.api}.log").open("ab") as log:
                api = _Api(step.api, apis[step.api], step, fakes.url, log)
                try:
                    if step.kind == "start":
                        time.sleep(IDLE_AFTER_S)
                        taken.start_s.append(api.start_s)
                        taken.idle_rss_kib.append(_rss_of(api.process.pid)[0])
                    elif step.kind == "conversation":
                        with _Sampler(api.process.pid) as sampler:
                            to_request, to_audio = _conversation(api, fakes, turns)
                        taken.conversation_peak_rss_kib.append(sampler.peak)
                        taken.conversation_hwm_kib.append(_rss_of(api.process.pid)[1])
                        taken.to_first_token_request_ms += to_request
                        taken.sentence_to_first_audio_ms += to_audio
                finally:
                    api.stop()
    about["loadavg_after"] = _read(Path("/proc/loadavg"))
    return {name: Results(**asdict(taken), machine=about) for name, taken in samples.items()}


def _target_directory() -> str:
    metadata = _output("cargo", "metadata", "--no-deps", "--format-version", "1")
    if metadata is None:
        raise argparse.ArgumentTypeError("`cargo metadata` failed: is cargo on PATH?")
    directory: str = json.loads(metadata)["target_directory"]
    return directory


def _api(spec: str) -> tuple[str, list[str]]:
    name, _, command = spec.partition("=")
    # `{target}`: Cargo's target directory (`just measure` names the release build so).
    if "{target}" in command:
        command = command.replace("{target}", shlex.quote(_target_directory()))
    words = shlex.split(command)
    if not NAME.fullmatch(name) or not words:
        raise argparse.ArgumentTypeError(f"{spec!r} is not NAME=COMMAND (NAME of [A-Za-z0-9_.-])")
    # A relative program is the caller's (`.venv/bin/python`): the apis run from their folders.
    if os.sep in words[0] or "/" in words[0]:
        # Absolute, not resolved: a venv's python is a link, and it finds its venv by its path.
        words[0] = os.path.abspath(words[0])  # noqa: PTH100 (Path.absolute keeps `..`)
    return name, words


def _positive(text: str) -> int:
    if not text.isdigit() or int(text) < 1:
        raise argparse.ArgumentTypeError(f"{text!r} is not a positive whole number")
    return int(text)


def main(argv: Sequence[str] | None = None) -> None:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--api", type=_api, action="append", required=True, metavar="NAME=COMMAND")
    parser.add_argument("--baseline", type=Path, action="append", default=[], metavar="FILE.json")
    parser.add_argument("--rounds", type=_positive, default=3)
    parser.add_argument("--starts", type=_positive, default=10)
    parser.add_argument("--turns", type=_positive, default=20, help="the first is a warm-up")
    parser.add_argument("--out", type=Path, default=Path("target/measurements"))
    args = parser.parse_args(argv)
    apis: dict[str, list[str]] = dict(args.api)
    if len(apis) < len(args.api):
        parser.error("two --api share a name")
    if args.turns < 2:
        parser.error("--turns must be at least 2: the first turn is a warm-up")
    baselines = {
        f"{path.stem} (baseline)": Results(**json.loads(path.read_text(encoding="utf-8")))
        for path in args.baseline
    }
    # The fakes' threads answer promptly, not after the interpreter's default 5 ms slice.
    sys.setswitchinterval(1e-4)
    with tempfile.TemporaryDirectory(prefix="vt-measure-") as work:
        results = measure(
            apis,
            rounds=args.rounds,
            starts=args.starts,
            turns=args.turns,
            work_root=Path(work),
            logs=args.out / "logs",
        )
    args.out.mkdir(parents=True, exist_ok=True)
    for name, result in results.items():
        text = json.dumps(asdict(result), indent=2) + "\n"
        (args.out / f"{name}.json").write_text(text, encoding="utf-8")
    print(markdown(results | baselines))
    about = next(iter(results.values())).machine
    floor = about["harness_floor_ms"]
    print(
        f"\nEach cell: median (first-third quartile), samples. The harness's own floor: "
        f"{floor['median']:.3f} ms ({floor['q1']:.3f}-{floor['q3']:.3f})."
    )
    print(f"\n```json\n{json.dumps(about, indent=2)}\n```")


if __name__ == "__main__":
    main()
