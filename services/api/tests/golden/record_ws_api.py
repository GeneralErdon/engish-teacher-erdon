"""Record `ws_api.json`: what the Python api answered on `/ws/session` under uvicorn, for
`services/api/tests/ws_api.rs`.

Run from the repository root, then commit both files (it takes about a minute: the keepalive is
recorded at its own 20 s):

    uv run python services/api/tests/golden/record_ws_api.py

The app is `create_app` itself, served by uvicorn (as locked: websockets' Sans-I/O protocol, which
uvicorn's `ws="auto"` picks) with the configuration `vt_api.__main__` gives it:
`server_header=False`, `timeout_graceful_shutdown=12`, and uvicorn's WebSocket defaults
(`ws_max_size` 16 MiB, `ws_ping_interval` and `ws_ping_timeout` 20 s, `ws_per_message_deflate`
on). Its container is a stand-in whose services are never reached, but for `store_failure`, whose
LLM service fails as a closed settings database does. Every exchange is raw bytes on a socket of
its own; the client masks its frames with the key `00 00 00 00`.

The sections:
- `plain`: HTTP requests without an upgrade to `/ws/session` and around it, with the answer's
  status, headers (but `date`) and body; `plain_with_ui` the same with `VT_UI_DIR` set.
- `elsewhere`: WebSocket upgrades on other paths, and the answer; `elsewhere_with_ui` the same
  with the UI mounted.
- `origins`: upgrades of `/ws/session` with `Host: HOST` and each `Origin` (none for `null`), and
  the status: 101 accepted, 403 refused, 500 when `urlsplit` raised.
- `refused`: the whole answer to a refused origin.
- `accepted`: the headers of a 101, without and with a `permessage-deflate` offer.
- `closes`: what the client read after each action on an accepted socket, as frames
  (`[opcode, payload]`, text as text, close payloads as `[code, reason]`), then `eof`.
- `keepalive`: the seconds, rounded, at which the server pinged and closed a client that never
  answers, and pinged one that answers each ping.
- `trusted_hosts`: local mode (`VT_LOCAL_ENGINES_DIR` set): an upgrade naming another `Host`.
- `access_lines`: what uvicorn logged at INFO for each exchange, the client's address as
  `{client}`; the logger's name is kept.
- `malformed`: handshakes websockets judged before the app ran (`MALFORMED`: a header removed,
  changed or added), each with the request as sent (its `Host` the server's address, written
  `{address}`), the answer, and its access lines; and two it took.
- `latin1_origins`: `origins` for origins holding bytes past ASCII, sent as latin-1.
- `bad_events`: each of `BAD_EVENTS` sent on a socket of its own, and the text frame that came
  back, as sent (`null` if the socket ended instead).
- `protocol_errors`: what the client read after each of `PROTOCOL_ERRORS`, as `closes` has it.
"""

import json
import logging
import re
import socket
import struct
import tempfile
import threading
import time
from contextlib import suppress
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import MagicMock

import uvicorn

from vt_api.config import Settings
from vt_api.main import create_app

OUTPUT = Path(__file__).with_name("ws_api.json")

HOST = "voice-tutor.lan:8080"
"""The `Host` of `origins`: a name and port of its own, so the cases hold on any server."""
KEY = "dGhlIHNhbXBsZSBub25jZQ=="
SIXTEEN_MIB = 16 * 1024 * 1024
ORIGINS = [
    None,
    "tauri://localhost",
    "http://tauri.localhost",
    "http://localhost:1420",
    "https://evil.example",
    "http://localhost:9999",
    f"http://{HOST}",
    f"https://{HOST}",
    f"HTTP://{HOST}",
    f"ws://{HOST}",
    f"http://{HOST}/",
    f"http://{HOST}/page?x=1#top",
    f"http://{HOST}?x",
    f"http://{HOST}#x",
    f"//{HOST}",
    HOST,
    "http://VOICE-TUTOR.LAN:8080",
    "http://voice-tutor.lan",
    f"http://{HOST}:1",
    f"http://user@{HOST}",
    f"http://{HOST}\\x",
    "http://voice-tutor.lan:80\t80",
    "Tauri://localhost",
    "tauri://localhost/",
    "null",
    "*",
    "",
    "http://[::1",
]
"""`None`: no `Origin` header."""

records: list[logging.LogRecord] = []


class Keep(logging.Handler):
    def emit(self, record: logging.LogRecord) -> None:
        records.append(record)


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
    return port


class FailingLlm:
    async def session_models(self) -> Any:
        raise RuntimeError("the settings database is closed")


def serve(settings: Settings, *, failing: bool = False) -> tuple[uvicorn.Server, threading.Thread]:
    container = SimpleNamespace(
        llm=FailingLlm() if failing else MagicMock(),
        learner=MagicMock(),
        speech=MagicMock(),
        notebook=MagicMock(),
    )
    server = uvicorn.Server(
        uvicorn.Config(
            create_app(settings, container=container),  # type: ignore[arg-type]
            host="127.0.0.1",
            port=free_port(),
            server_header=False,
            timeout_graceful_shutdown=12,
            log_config=None,
        )
    )
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    while not server.started:
        time.sleep(0.01)
    return server, thread


def stop(server: uvicorn.Server, thread: threading.Thread) -> None:
    server.should_exit = True
    thread.join(20)


def port_of(server: uvicorn.Server) -> int:
    return int(server.config.port)


def upgrade(path: str, host: str, headers: list[tuple[str, str]]) -> bytes:
    lines = [
        f"GET {path} HTTP/1.1",
        f"Host: {host}",
        "Upgrade: websocket",
        "Connection: Upgrade",
        f"Sec-WebSocket-Key: {KEY}",
        "Sec-WebSocket-Version: 13",
        *[f"{name}: {value}" for name, value in headers],
    ]
    return ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1")


def read_head(sock: socket.socket) -> tuple[int, dict[str, str], bytes]:
    """The answer's status, headers (lower-case names, `date` left out) and, for an answer
    that is not a 101, its body (read to the end)."""
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = sock.recv(1)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    status_line, *header_lines = head.decode("latin-1").split("\r\n")
    status = int(status_line.split(" ")[1])
    headers = {}
    for line in header_lines:
        name, _, value = line.partition(":")
        if name.lower() != "date":
            headers[name.lower()] = value.strip()
    body = rest
    if status != 101:
        while chunk := sock.recv(65536):
            body += chunk
    return status, headers, body


def exchange(port: int, request: bytes) -> dict[str, Any]:
    with socket.create_connection(("127.0.0.1", port)) as sock:
        sock.settimeout(10)
        sock.sendall(request)
        status, headers, body = read_head(sock)
    return {"status": status, "headers": headers, "body": body.decode("utf-8")}


def opened(port: int, path: str = "/ws/session") -> socket.socket:
    sock = socket.create_connection(("127.0.0.1", port))
    sock.settimeout(10)
    sock.sendall(upgrade(path, f"127.0.0.1:{port}", []))
    status, _, _ = read_head(sock)
    assert status == 101, status
    return sock


def frame(opcode: int, payload: bytes, *, fin: bool = True) -> bytes:
    """A client frame, masked with the key 00 00 00 00 (the payload unchanged)."""
    head = bytes([(0x80 if fin else 0) | opcode])
    size = len(payload)
    if size < 126:
        head += bytes([0x80 | size])
    elif size < 65536:
        head += bytes([0x80 | 126]) + struct.pack("!H", size)
    else:
        head += bytes([0x80 | 127]) + struct.pack("!Q", size)
    return head + b"\x00\x00\x00\x00" + payload


def read_frames(sock: socket.socket, quiet_s: float = 3.0) -> list[Any]:
    """Every frame the server sends until it closes the connection (`"eof"`) or says nothing
    for `quiet_s` (`"open"`)."""
    sock.settimeout(quiet_s)
    buffer = b""
    frames: list[Any] = []
    while True:
        try:
            chunk = sock.recv(65536)
        except TimeoutError:
            frames.append("open")
            return frames
        except ConnectionResetError:
            frames.append("reset")
            return frames
        if not chunk:
            frames.append("eof")
            return frames
        buffer += chunk
        while len(buffer) >= 2:
            opcode, size, offset = buffer[0] & 0x0F, buffer[1] & 0x7F, 2
            if size == 126:
                size, offset = struct.unpack("!H", buffer[2:4])[0], 4
            elif size == 127:
                size, offset = struct.unpack("!Q", buffer[2:10])[0], 10
            if len(buffer) < offset + size:
                break
            payload, buffer = buffer[offset : offset + size], buffer[offset + size :]
            if opcode == 8:
                code = struct.unpack("!H", payload[:2])[0] if payload else None
                frames.append([opcode, [code, payload[2:].decode()]])
            elif opcode == 1:
                frames.append([opcode, json.loads(payload)])
            else:
                frames.append([opcode, payload.hex()])


def send_quietly(sock: socket.socket, data: bytes) -> None:
    """The server may close before it has read everything: what it did not read is lost."""
    with suppress(OSError):
        sock.sendall(data)


def closes(port: int) -> dict[str, list[Any]]:
    results: dict[str, list[Any]] = {}

    def run(name: str, *data: bytes) -> None:
        with opened(port) as sock:
            for chunk in data:
                send_quietly(sock, chunk)
            results[name] = read_frames(sock)

    dance = frame(1, b'{"type": "dance", "v": 1}')
    run("session_end", frame(1, b'{"type": "session.end", "v": 1}'))
    run("invalid_utf8", frame(1, b"\xff\xfe"))
    run("binary_of_16_mib_then_a_bad_event", frame(2, bytes(SIXTEEN_MIB)), dance)
    run("text_of_16_mib", frame(1, b"[" + b" " * (SIXTEEN_MIB - 2) + b"]"))
    run("binary_over_16_mib", frame(2, bytes(SIXTEEN_MIB + 1)))
    run("text_over_16_mib", frame(1, b"a" * (SIXTEEN_MIB + 1)))
    half = SIXTEEN_MIB // 2
    run(
        "fragments_over_16_mib",
        frame(2, bytes(half), fin=False),
        frame(0, bytes(half + 1)),
    )
    run("client_ping", frame(9, b"hi"))
    run("client_close", frame(8, struct.pack("!H", 1000)))
    return results


def keepalive(port: int) -> dict[str, list[Any]]:
    """At 20 s each: about a minute, the two clients side by side."""
    found: dict[str, list[Any]] = {}

    def answering() -> None:
        with opened(port) as sock:
            began = time.monotonic()
            pings: list[Any] = []
            sock.settimeout(1)
            buffer = b""
            while time.monotonic() - began < 50:
                try:
                    chunk = sock.recv(64)
                except TimeoutError:
                    continue
                if not chunk:
                    pings.append("eof")
                    break
                buffer += chunk
                while len(buffer) >= 2 and len(buffer) >= 2 + (buffer[1] & 0x7F):
                    opcode, size = buffer[0] & 0x0F, buffer[1] & 0x7F
                    payload, buffer = buffer[2 : 2 + size], buffer[2 + size :]
                    pings.append([opcode, round(time.monotonic() - began), len(payload)])
                    if opcode == 9:
                        sock.sendall(frame(10, payload))
            found["answers"] = pings

    def silent() -> None:
        """Each frame as `[opcode, second, payload size]`, a close as `[8, second, [code,
        reason]]`, then `["eof", second]`."""
        with opened(port) as sock:
            began = time.monotonic()
            sock.settimeout(60)
            frames = []
            buffer = b""
            while True:
                chunk = sock.recv(64)
                if not chunk:
                    frames.append(["eof", round(time.monotonic() - began)])
                    break
                buffer += chunk
                while len(buffer) >= 2 and len(buffer) >= 2 + (buffer[1] & 0x7F):
                    opcode, size = buffer[0] & 0x0F, buffer[1] & 0x7F
                    payload, buffer = buffer[2 : 2 + size], buffer[2 + size :]
                    entry: list[Any] = [opcode, round(time.monotonic() - began)]
                    if opcode == 8:
                        entry.append([struct.unpack("!H", payload[:2])[0], payload[2:].decode()])
                    else:
                        entry.append(len(payload))
                    frames.append(entry)
            found["never_answers"] = frames

    threads = [threading.Thread(target=silent), threading.Thread(target=answering)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(90)
    return found


def shutdown_close() -> list[Any]:
    server, thread = serve(Settings(_env_file=None))
    with opened(port_of(server)) as sock:
        time.sleep(0.2)
        server.should_exit = True
        frames = read_frames(sock)
    thread.join(20)
    return frames


def store_failure() -> list[Any]:
    server, thread = serve(Settings(_env_file=None), failing=True)
    with opened(port_of(server)) as sock:
        sock.sendall(frame(1, b'{"type": "session.start", "v": 1}'))
        frames = read_frames(sock)
    stop(server, thread)
    return frames


def access_lines(since: int) -> list[list[str]]:
    lines = []
    for record in records[since:]:
        message = record.getMessage()
        if record.levelno != logging.INFO or not re.match(r"127\.0\.0\.1:\d+ - ", message):
            continue
        lines.append([record.name, re.sub(r"^127\.0\.0\.1:\d+", "{client}", message)])
    return lines


LATIN1_ORIGINS = [f"http://{HOST}é", "https://evil.exampleÿ", "é"]
"""Origins holding bytes past ASCII (each sent as one latin-1 byte), with `Host: HOST`."""

BASE_HANDSHAKE = [
    ("Upgrade", "websocket"),
    ("Connection", "Upgrade"),
    ("Sec-WebSocket-Key", KEY),
    ("Sec-WebSocket-Version", "13"),
]

MALFORMED: list[tuple[str, str, str, list[tuple[str, str]]]] = [
    # (name, method, path, headers): BASE_HANDSHAKE with a header changed (value "") or added.
    ("no_key", "GET", "/ws/session", [("Sec-WebSocket-Key", "")]),
    ("short_key", "GET", "/ws/session", [("Sec-WebSocket-Key", "abc")]),
    ("version_8", "GET", "/ws/session", [("Sec-WebSocket-Version", "8")]),
    ("no_version", "GET", "/ws/session", [("Sec-WebSocket-Version", "")]),
    ("post", "POST", "/ws/session", []),
    ("no_key_elsewhere", "GET", "/other", [("Sec-WebSocket-Key", "")]),
    (
        "no_key_refused_origin",
        "GET",
        "/ws/session",
        [("Sec-WebSocket-Key", ""), ("Origin", "https://evil.example")],
    ),
    ("connection_tokens", "GET", "/ws/session", [("Connection", "keep-alive, Upgrade")]),
    ("upgrade_capitalised", "GET", "/ws/session", [("Upgrade", "WebSocket")]),
]
"""Handshakes websockets judged before the app ran, and two it took."""

BAD_EVENTS = [
    "not json",
    "",
    "{",
    "[1, 2",
    "[]",
    "null",
    '"x"',
    "NaN",
    "é",
    "\U0001f600",
    "\u0000",
    '{"v": 1}',
    '{"type": "dance", "v": 1}',
    '{"type": "input.text", "v": 1}',
    '{"type": "input.text", "v": 1, "text": 5}',
    '{"type": "session.start", "v": 2}',
    '{"type": "session.start", "v": 1, "extra": true}',
    '{"type": "session.start", "v": 1, "speak": "maybe"}',
    '{"type": "input.text", "v": 1, "text": "' + "a" * 200,
    '{"a": 1, "a": 2}',
]
"""Text frames that are not a client event: the `bad_event` frame each gets, as sent."""


def unmasked(opcode: int, payload: bytes) -> bytes:
    """A frame without a mask, as only a server may send one."""
    return bytes([0x80 | opcode, len(payload)]) + payload


PROTOCOL_ERRORS: list[tuple[str, list[bytes]]] = [
    ("unmasked", [unmasked(1, b'{"type": "dance", "v": 1}')]),
    ("reserved_bits", [bytes([0xC1]) + frame(1, b"hi")[1:]]),
    ("unknown_opcode", [frame(3, b"hi")]),
    ("long_ping", [frame(9, b"p" * 126)]),
    ("fragmented_ping", [frame(9, b"hi", fin=False)]),
    ("lone_continuation", [frame(0, b"hi")]),
    ("text_inside_fragments", [frame(2, b"ab", fin=False), frame(1, b"hi")]),
    ("close_code_999", [frame(8, struct.pack("!H", 999))]),
    ("close_of_one_byte", [frame(8, b"\x03")]),
    ("close_reason_not_utf8", [frame(8, struct.pack("!H", 1000) + b"\xff")]),
]
"""Frames that break the protocol, each sent on a socket of its own (`reserved_bits`: RSV1 set
on a text frame, no extension negotiated)."""


def protocol_errors(port: int) -> dict[str, list[Any]]:
    found = {}
    for name, frames in PROTOCOL_ERRORS:
        with opened(port) as sock:
            for data in frames:
                send_quietly(sock, data)
            found[name] = read_frames(sock)
    return found


def raw_request(method: str, path: str, host: str, headers: list[tuple[str, str]]) -> bytes:
    lines = [f"{method} {path} HTTP/1.1", f"Host: {host}"]
    lines += [f"{name}: {value}" for name, value in headers]
    return ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1")


def malformed(
    port: int, loopback: str, logged: Any, lines: dict[str, list[list[str]]]
) -> list[dict[str, Any]]:
    cases = []
    for name, method, path, changes in MALFORMED:
        headers = dict(BASE_HANDSHAKE)
        extra = []
        for header, value in changes:
            if header in headers:
                headers[header] = value
            else:
                extra.append((header, value))
        kept = [(header, value) for header, value in headers.items() if value] + extra
        request = raw_request(method, path, loopback, kept)
        answer: dict[str, Any] = {}

        def act(request: bytes = request, answer: dict[str, Any] = answer) -> None:
            answer.update(exchange_head(port, request))

        logged(f"malformed_{name}", act)
        cases.append(
            {
                "name": name,
                "request": request.decode("latin-1").replace(loopback, "{address}"),
                **answer,
                "access_lines": lines[f"malformed_{name}"],
            }
        )
    return cases


def exchange_head(port: int, request: bytes) -> dict[str, Any]:
    """`exchange`, but a 101 is not read further: the socket is closed at once."""
    with socket.create_connection(("127.0.0.1", port)) as sock:
        sock.settimeout(10)
        sock.sendall(request)
        status, headers, body = read_head(sock)
    return {"status": status, "headers": headers, "body": body.decode("utf-8")}


def bad_events(port: int) -> list[dict[str, Any]]:
    """Each on a socket of its own: the text frame it got, or `None` when the socket ended."""
    found = []
    for text in BAD_EVENTS:
        with opened(port) as sock:
            sock.sendall(frame(1, text.encode()))
            found.append({"text": text, "frame": read_frames_until_text(sock)})
    return found


def read_frames_until_text(sock: socket.socket) -> str | None:
    """The next text frame's payload, as sent; `None` if the connection ends first."""
    sock.settimeout(10)
    buffer = b""
    while True:
        chunk = sock.recv(65536)
        if not chunk:
            return None
        buffer += chunk
        while len(buffer) >= 2:
            opcode, size, offset = buffer[0] & 0x0F, buffer[1] & 0x7F, 2
            if size == 126:
                size, offset = struct.unpack("!H", buffer[2:4])[0], 4
            if len(buffer) < offset + size:
                break
            payload, buffer = buffer[offset : offset + size], buffer[offset + size :]
            if opcode == 1:
                assert not buffer, buffer
                return payload.decode()


def main() -> None:
    root = logging.getLogger()
    root.addHandler(Keep())
    root.setLevel(logging.INFO)
    golden: dict[str, Any] = {"host": HOST}

    server, thread = serve(Settings(_env_file=None))
    port = port_of(server)
    loopback = f"127.0.0.1:{port}"

    def plain(method: str, path: str) -> dict[str, Any]:
        request = f"{method} {path} HTTP/1.1\r\nHost: {loopback}\r\nConnection: close\r\n\r\n"
        answer = exchange(port, request.encode())
        return {"method": method, "path": path, **answer}

    plain_cases = [
        ("GET", "/ws/session"),
        ("HEAD", "/ws/session"),
        ("POST", "/ws/session"),
        ("GET", "/ws/session/"),
        ("GET", "/ws/session?x=1"),
    ]
    golden["plain"] = [plain(method, path) for method, path in plain_cases]
    elsewhere = ["/other", "/", "/healthz", "/openapi.json", "/ws/session/", "/ws"]
    golden["elsewhere"] = [
        {"path": path, **exchange(port, upgrade(path, loopback, []))} for path in elsewhere
    ]
    golden["origins"] = [
        {
            "origin": origin,
            "status": exchange(
                port, upgrade("/ws/session", HOST, [] if origin is None else [("Origin", origin)])
            )["status"],
        }
        for origin in ORIGINS
    ]
    golden["refused"] = exchange(
        port, upgrade("/ws/session", loopback, [("Origin", "https://evil.example")])
    )
    with socket.create_connection(("127.0.0.1", port)) as sock:
        sock.settimeout(10)
        sock.sendall(upgrade("/ws/session", loopback, []))
        _, plain_headers, _ = read_head(sock)
    offer = ("Sec-WebSocket-Extensions", "permessage-deflate; client_max_window_bits")
    with socket.create_connection(("127.0.0.1", port)) as sock:
        sock.settimeout(10)
        sock.sendall(upgrade("/ws/session", loopback, [offer]))
        _, deflate_headers, _ = read_head(sock)
    golden["accepted"] = {"plain": plain_headers, "deflate_offered": deflate_headers}
    golden["closes"] = closes(port)
    golden["keepalive"] = keepalive(port)

    # The access lines, each exchange on its own.
    lines: dict[str, list[list[str]]] = {}

    def logged(name: str, act: Any) -> None:
        time.sleep(0.2)
        since = len(records)
        act()
        time.sleep(0.2)
        lines[name] = access_lines(since)

    def accepted() -> None:
        with socket.create_connection(("127.0.0.1", port)) as sock:
            sock.settimeout(10)
            sock.sendall(upgrade("/ws/session?x=1", loopback, []))
            read_head(sock)

    logged("accepted", accepted)
    logged(
        "refused_origin",
        lambda: exchange(
            port, upgrade("/ws/session", loopback, [("Origin", "https://evil.example")])
        ),
    )
    logged("elsewhere", lambda: exchange(port, upgrade("/other", loopback, [])))
    logged("plain_get", lambda: plain("GET", "/ws/session"))
    golden["malformed"] = malformed(port, loopback, logged, lines)
    golden["latin1_origins"] = [
        {
            "origin": origin,
            "status": exchange(port, upgrade("/ws/session", HOST, [("Origin", origin)]))["status"],
        }
        for origin in LATIN1_ORIGINS
    ]
    golden["bad_events"] = bad_events(port)
    golden["protocol_errors"] = protocol_errors(port)
    stop(server, thread)

    with tempfile.TemporaryDirectory() as folder:
        ui = Path(folder) / "ui"
        ui.mkdir()
        (ui / "index.html").write_text("<h1>voice-tutor</h1>")
        server, thread = serve(Settings(_env_file=None, ui_dir=ui))
        port = port_of(server)
        loopback = f"127.0.0.1:{port}"
        golden["plain_with_ui"] = [plain(method, path) for method, path in plain_cases]
        golden["elsewhere_with_ui"] = [
            {"path": path, **exchange(port, upgrade(path, loopback, []))}
            for path in [*elsewhere, "/index.html"]
        ]
        stop(server, thread)

        server, thread = serve(Settings(_env_file=None, local_engines_dir=Path(folder)))
        port = port_of(server)
        bad_host = upgrade("/ws/session", "evil.example", [])
        golden["trusted_hosts"] = exchange(port, bad_host)
        logged("trusted_hosts", lambda: exchange(port, bad_host))
        stop(server, thread)

    golden["closes"]["shutdown"] = shutdown_close()
    golden["closes"]["store_failure"] = store_failure()
    golden["access_lines"] = lines
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


main()
