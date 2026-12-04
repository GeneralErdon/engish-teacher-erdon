import asyncio
import json
import logging
import os
import re
import socket
import threading
from collections.abc import AsyncIterator, Callable, Sequence
from datetime import datetime, timedelta
from pathlib import Path, PurePosixPath
from types import TracebackType
from typing import Any, Self

import httpx2 as httpx
import pytest
import uvicorn
from fastapi.testclient import TestClient
from websockets.asyncio.client import ClientConnection, connect
from websockets.exceptions import ConnectionClosed

from vt_api import __version__
from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.adapters.sql.database import DatabaseKeyError
from vt_api.config import Settings
from vt_api.container import build_container
from vt_api.domain.notebook.frontmatter import split_front_matter
from vt_api.domain.notebook.paths import session_path
from vt_api.domain.notebook.session import SessionRecord, render_session_note
from vt_api.main import create_app
from vt_api.ports.notebook import Entry, Stamp
from vt_api.services.notebook_worker import NotebookWorker
from vt_api.teacher import prompts
from vt_contracts.health import HealthResponse
from vt_contracts.notebook import NotebookSettings


def _client(settings: Settings) -> httpx.AsyncClient:
    transport = httpx.ASGITransport(app=create_app(settings))
    return httpx.AsyncClient(transport=transport, base_url="http://test")


@pytest.fixture
async def client() -> AsyncIterator[httpx.AsyncClient]:
    async with _client(Settings(_env_file=None)) as client:
        yield client


async def test_healthz(client: httpx.AsyncClient) -> None:
    response = await client.get("/healthz")

    assert response.status_code == 200
    assert HealthResponse.model_validate_json(response.content) == HealthResponse(
        status="ok", service="api", version=__version__
    )


@pytest.mark.parametrize("origin", ["tauri://localhost", "http://tauri.localhost"])
async def test_cors_allows_the_desktop_app(client: httpx.AsyncClient, origin: str) -> None:
    response = await client.get("/healthz", headers={"Origin": origin})

    assert response.headers["access-control-allow-origin"] == origin


async def test_cors_rejects_other_origins(client: httpx.AsyncClient) -> None:
    response = await client.get("/healthz", headers={"Origin": "https://evil.example"})

    assert "access-control-allow-origin" not in response.headers


async def test_serves_the_ui_without_shadowing_the_api(tmp_path: Path) -> None:
    (tmp_path / "index.html").write_text("<h1>voice-tutor</h1>")

    async with _client(Settings(_env_file=None, ui_dir=tmp_path)) as client:
        page = await client.get("/")
        health = await client.get("/healthz")

    assert page.text == "<h1>voice-tutor</h1>"
    assert health.status_code == 200


def _local(tmp_path: Path, *, keyring: bool = True, **changes: Any) -> Settings:
    """The production wiring, with the database, the key file and the learning folder
    (`VT_NOTES_DIR`, `notes/`) in `tmp_path`; `changes` are more settings."""
    values: dict[str, Any] = {
        "database_url": f"sqlite:///{tmp_path}/voice-tutor.db",
        "secret_key_file": tmp_path / "secret.key",
        "keyring": keyring,
        "notes_dir": tmp_path / "notes",
        **changes,
    }
    return Settings(_env_file=None, **values)


def test_lifespan_opens_the_encrypted_database(tmp_path: Path) -> None:
    with TestClient(create_app(_local(tmp_path))) as client:
        assert client.get("/healthz").status_code == 200
        saved = client.put("/v1/learner", json={"level": "C1", "explanations": "english"})
        assert saved.status_code == 200

    # No keyring in tests: a key file was created, and it opens the database again.
    assert (tmp_path / "secret.key").stat().st_mode & 0o777 == 0o600
    with TestClient(create_app(_local(tmp_path, keyring=False))) as client:
        assert client.get("/v1/learner").json()["level"] == "C1"


def test_the_api_does_not_start_with_the_wrong_key(tmp_path: Path) -> None:
    with TestClient(create_app(_local(tmp_path))):
        pass
    (tmp_path / "secret.key").unlink()

    with (
        pytest.raises(DatabaseKeyError, match="encrypted with another key"),
        TestClient(create_app(_local(tmp_path))),
    ):
        pass


# ---------------------------------------------------------------- the learning folder


@pytest.mark.parametrize(
    ("notes_dir", "where"),
    [
        pytest.param("{tmp}/notes", "{tmp}/notes", id="absolute"),
        pytest.param("~/learning", "{tmp}/home/learning", id="home"),
        pytest.param("learning", "{tmp}/cwd/learning", id="relative"),
    ],
)
def test_the_learning_folder_is_vt_notes_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, notes_dir: str, where: str
) -> None:
    """Until another folder is saved, the folder in use is `VT_NOTES_DIR`, made absolute: `~` is
    the api user's home, and a relative path starts where the api runs."""
    (tmp_path / "home").mkdir()
    (tmp_path / "cwd").mkdir()
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.chdir(tmp_path / "cwd")
    settings = _local(tmp_path, notes_dir=Path(notes_dir.format(tmp=tmp_path)))

    with TestClient(create_app(settings)) as client:
        response = client.get("/v1/notebook")

    assert response.status_code == 200
    view = response.json()
    assert (view["folder"], view["folder_source"]) == (where.format(tmp=tmp_path), "environment")


def _closed_port_url() -> str:
    """A local URL nothing listens on: a provider call there fails at once, and nothing leaves."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
    return f"http://127.0.0.1:{port}/v1"


def _pending_note(notes_dir: Path) -> Path:
    """A conversation an earlier run saved but could not take notes on: `notes: pending`."""
    started = datetime(2026, 12, 1, 15, 30, 12).astimezone()
    record = SessionRecord(started=started, level="B1", conversation_model="Ollama · gemma")
    record.learner("t1", "Yesterday I goed to an interview.", "text")
    record.tutor("t1", "That sounds exciting! How did it go?", interrupted=False)
    note = notes_dir / session_path(started, set())
    note.parent.mkdir(parents=True)
    note.write_text(render_session_note(record, started + timedelta(minutes=20)), "utf-8")
    return note


def _front_matter(note: Path) -> dict[str, object]:
    return split_front_matter(note.read_text(encoding="utf-8"))[0]


def _note_takers() -> list[asyncio.Task[Any]]:
    """The note-taker loops running in this event loop."""
    return [
        task
        for task in asyncio.all_tasks()
        if getattr(task.get_coro(), "__qualname__", None) == "NotebookWorker.run"
    ]


async def test_the_note_taker_starts_and_stops_with_the_api(tmp_path: Path) -> None:
    """`build_container` builds the notebook and its note-taker and starts it: a note an
    earlier run left pending is taken up at once (here its provider is down, so the attempt is
    recorded in the note). On exit the note-taker stops.

    The wiring itself (ledger, Task 6 → 7/9): the service and the worker share ONE
    `state.json` lock, and the worker reads Automatic material from the saved settings."""
    note = _pending_note(tmp_path / "notes")
    settings = _local(tmp_path, keyring=False, llm_base_url=_closed_port_url())

    async with build_container(settings) as container:
        notebook = container.notebook
        worker = notebook._worker
        assert isinstance(worker, NotebookWorker)
        assert len(_note_takers()) == 1
        async with asyncio.timeout(30):
            await worker.drain()

        meta = _front_matter(note)
        assert (meta["notes"], meta["notes_attempts"]) == ("pending", 1)
        assert "Could not connect" in str(meta["notes_error"])
        assert worker._state_lock is notebook.state_lock
        assert await worker._auto_material() is False
        await notebook.save(NotebookSettings(auto_material=True))
        assert await worker._auto_material() is True

    assert _note_takers() == []


# ---------------------------------------------------------------- the learning folder: audit

TIMEOUT_S = 10.0
"""Long enough never to fire on a working api; a broken one fails instead of hanging."""


@pytest.mark.parametrize("how", ["missing", "a-file", "under-a-file", "unreadable"])
def test_the_api_starts_with_an_unusable_vt_notes_dir(tmp_path: Path, how: str) -> None:
    """`VT_NOTES_DIR` is missing (not created yet), a file, under a file, or a folder the api's
    user cannot read (with a note an earlier run left pending inside). The api still starts:
    Settings is where the learner fixes the folder, and the status says what is wrong."""
    notes_dir = tmp_path / "notes"
    if how == "a-file":
        notes_dir.write_text("not a folder", encoding="utf-8")
    elif how == "under-a-file":
        (tmp_path / "a-file").write_text("not a folder", encoding="utf-8")
        notes_dir = tmp_path / "a-file" / "notes"
    elif how == "unreadable":
        if os.geteuid() == 0:
            pytest.skip("root reads any folder")
        _pending_note(notes_dir)
        notes_dir.chmod(0o000)

    try:
        with TestClient(create_app(_local(tmp_path, keyring=False, notes_dir=notes_dir))) as client:
            health = client.get("/healthz")
            view = client.get("/v1/notebook")
    finally:
        if how == "unreadable":
            notes_dir.chmod(0o755)

    assert health.status_code == 200
    assert view.status_code == 200, view.text
    body = view.json()
    assert (body["folder"], body["folder_source"]) == (str(notes_dir), "environment")
    if how == "unreadable":
        assert "Permission denied" in body["last_error"]
    if how == "missing":
        assert not notes_dir.exists()  # nothing written until there is something to write


async def test_the_api_starts_while_its_learning_folder_hangs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The learning folder is on a drive that stops answering (a network share or NAS gone to
    sleep, an external disk spinning up): every look at it waits. The api still starts at
    once, as it does for a folder it cannot read, and as a conversation's start does for the
    memory (`MEMORY_TIMEOUT_S`): taking up what an earlier run left pending must not keep
    Settings and conversations from opening."""
    _pending_note(tmp_path / "notes")
    drive_wakes = threading.Event()
    asked = threading.Event()
    """The drive was looked at, and is hanging."""
    listing, scanning = LocalFolderStore._list, LocalFolderStore._scan

    # Both walks of the folder hang: the pending notes are found through `scan` (the read
    # cache), other listings go through `list`.
    def hung_list(
        store: LocalFolderStore, directory: PurePosixPath, recursive: bool
    ) -> list[PurePosixPath]:
        asked.set()
        drive_wakes.wait(TIMEOUT_S)
        return listing(store, directory, recursive)

    def hung_scan(
        store: LocalFolderStore, directory: PurePosixPath, recursive: bool
    ) -> list[Entry]:
        asked.set()
        drive_wakes.wait(TIMEOUT_S)
        return scanning(store, directory, recursive)

    monkeypatch.setattr(LocalFolderStore, "_list", hung_list)
    monkeypatch.setattr(LocalFolderStore, "_scan", hung_scan)
    settings = _local(tmp_path, keyring=False, llm_base_url=_closed_port_url())
    started, leave = asyncio.Event(), asyncio.Event()
    hanging: list[bool] = []
    """Whether a look at the folder was hanging when the api came up."""

    async def api() -> None:
        async with build_container(settings):
            hanging.append(asked.is_set())
            started.set()
            await leave.wait()

    running = asyncio.create_task(api())
    waiting = asyncio.create_task(started.wait())
    try:
        done, _ = await asyncio.wait([waiting], timeout=3.0)
    finally:
        drive_wakes.set()
        leave.set()
        await asyncio.wait_for(running, TIMEOUT_S)
        waiting.cancel()

    assert done, "the api waited for the learning folder before starting"
    assert hanging == [True], "nothing was waiting for the folder: the test proved nothing"


def _sse(texts: Sequence[str]) -> bytes:
    chunks = [
        {
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}],
        }
        for text in texts
    ]
    return (
        "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"
    ).encode()


type Reply = Callable[[str], Sequence[str] | None]
"""The streamed answer to a chat call, from its system prompt; `None` holds the call."""


class FakeLlm:
    """An OpenAI-compatible chat server on a local port, for the production wiring's real HTTP
    clients (`VT_LLM_BASE_URL`). A held call waits until its client hangs up."""

    def __init__(self, reply: Reply) -> None:
        self._reply = reply
        self._server: asyncio.Server | None = None
        self.asked: list[str] = []
        """The system prompt of every call, in order."""
        self.held = asyncio.Event()
        """A call is being held."""
        self.hung_up = asyncio.Event()
        """A held call's client went away."""

    @property
    def url(self) -> str:
        assert self._server is not None
        port: int = self._server.sockets[0].getsockname()[1]
        return f"http://127.0.0.1:{port}/v1"

    async def __aenter__(self) -> Self:
        self._server = await asyncio.start_server(self._serve, "127.0.0.1", 0)
        return self

    async def __aexit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        trace: TracebackType | None,
    ) -> None:
        assert self._server is not None
        self._server.close()
        self._server.close_clients()
        await self._server.wait_closed()

    async def _serve(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            while True:  # one call after another on a kept-alive connection
                head = await reader.readuntil(b"\r\n\r\n")
                length = re.search(rb"(?im)^content-length: *(\d+)", head)
                body = await reader.readexactly(int(length[1]) if length else 0)
                system = json.loads(body)["messages"][0]["content"] if body else ""
                self.asked.append(system)
                texts = self._reply(system)
                if texts is None:
                    self.held.set()
                    await reader.read()  # until the client hangs up
                    self.hung_up.set()
                    return
                payload = _sse(texts)
                writer.write(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n"
                    + f"content-length: {len(payload)}\r\n\r\n".encode()
                    + payload
                )
                await writer.drain()
        except asyncio.IncompleteReadError, ConnectionError:
            pass
        finally:
            writer.close()


NOTES_PROMPT = prompts.NOTES.template.split(" for an English learner")[0]
"""How the Notes pass's system prompt starts."""
REQUESTED = "phrasal verbs exercises"
NOTES_ANSWER = json.dumps(
    {
        "title": "An interview",
        "summary": "Habló de una entrevista de trabajo.",
        "topic": "Job interview",
        "mistakes": [
            {
                "key": "past-simple-irregular",
                "label": "Pasado simple irregular",
                "examples": ["I goed → I went"],
            }
        ],
        "vocabulary": [],
        "progress": {},
        "verdicts": [],
        "requests": [REQUESTED],
    }
)
"""The Notes model's answer: a mistake, and a request the learner made in the conversation."""


async def test_shutdown_drops_a_notes_pass_waiting_on_its_model(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """The api stops while the Notes model is still thinking (a local model can take minutes).
    The pass is dropped: its call is hung up, nothing of it runs once the api has stopped (so
    nothing uses a client or the database after they closed), and the note stays pending, with
    no attempt counted, for the next start."""
    note = _pending_note(tmp_path / "notes")
    caplog.set_level(logging.WARNING)
    async with FakeLlm(lambda system: None) as llm:
        settings = _local(tmp_path, keyring=False, llm_base_url=llm.url)
        async with asyncio.timeout(TIMEOUT_S):
            async with build_container(settings) as container:
                worker = container.notebook._worker
                assert isinstance(worker, NotebookWorker)
                await llm.held.wait()
            await llm.hung_up.wait()

    assert [system.startswith(NOTES_PROMPT) for system in llm.asked] == [True]
    assert _note_takers() == []
    assert worker._finishing == set()
    meta = _front_matter(note)
    assert (meta["notes"], meta["notes_attempts"], meta["notes_error"]) == ("pending", 0, None)
    assert [r.getMessage() for r in caplog.records if r.levelno >= logging.WARNING] == []


async def test_shutdown_returns_once_the_notes_already_answered_are_written(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Ledger (Task 7): once the Notes model has answered, its results are written whole even
    if the api shuts down. Here the api stops while the answer's first write (the note) is on
    its way to a slow drive (0.2 s).

    uvicorn runs the api in `asyncio.run`, which cancels every task still running once the
    lifespan has shut down; so the writes must be done when `build_container` exits, not
    merely left running: the note done, and the request the learner made in the conversation
    queued in `state.json` (the note's `requests` alone never queue it again)."""
    notes_dir = tmp_path / "notes"
    note = _pending_note(notes_dir)
    writing, drive_answers = threading.Event(), threading.Event()
    write_if_unchanged = LocalFolderStore._write_if_unchanged

    def slow_note_write(
        store: LocalFolderStore, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        if path.parent == PurePosixPath("sessions") and "notes: done" in text:
            writing.set()
            drive_answers.wait(TIMEOUT_S)
        return write_if_unchanged(store, path, text, expected)

    monkeypatch.setattr(LocalFolderStore, "_write_if_unchanged", slow_note_write)

    def reply(system: str) -> Sequence[str] | None:
        return [NOTES_ANSWER] if system.startswith(NOTES_PROMPT) else None

    worker: NotebookWorker | None = None
    async with FakeLlm(reply) as llm:
        settings = _local(tmp_path, keyring=False, llm_base_url=llm.url)
        try:
            async with asyncio.timeout(TIMEOUT_S):
                async with build_container(settings) as container:
                    assert isinstance(container.notebook._worker, NotebookWorker)
                    worker = container.notebook._worker
                    await asyncio.to_thread(writing.wait, TIMEOUT_S)  # answered; writing
                    asyncio.get_running_loop().call_later(0.2, drive_answers.set)
                # The api has stopped.
                meta = _front_matter(note)
                state_file = notes_dir / ".tutor" / "state.json"
                state = json.loads(state_file.read_text("utf-8")) if state_file.exists() else {}
        finally:
            drive_answers.set()
            if worker is not None and worker._finishing:
                await asyncio.wait(list(worker._finishing), timeout=TIMEOUT_S)

    assert meta["notes"] == "done", "the api stopped before the answered note was written"
    assert [request["text"] for request in state.get("requests", [])] == [REQUESTED], (
        "the request made in the conversation was lost"
    )


async def _closed(ws: ClientConnection) -> ConnectionClosed:
    """Reads until the server closes the socket; how it closed it."""
    try:
        while True:
            await ws.recv()
    except ConnectionClosed as closed:
        return closed


async def _until(ws: ClientConnection, kinds: set[str]) -> list[dict[str, Any]]:
    """Events up to the moment one of each type in `kinds` has arrived."""
    events: list[dict[str, Any]] = []
    while kinds - {event["type"] for event in events}:
        frame = await ws.recv()
        if isinstance(frame, str):
            events.append(json.loads(frame))
    return events


async def test_a_conversation_open_when_the_api_stops_is_saved(tmp_path: Path) -> None:
    """`docker stop` or Ctrl+C mid-conversation, on the real server. uvicorn closes the socket
    (1012) and waits for the conversation to end before the lifespan closes the database and
    the clients, so the note is written where Settings says (the database still answers), with
    the turn and its correction. The Notes pass it queues on the way out is dropped: the note
    stays pending for the next start."""
    correction = json.dumps(
        {
            "corrected": "Yesterday I went to an interview.",
            "items": [
                {
                    "original": "goed",
                    "suggestion": "went",
                    "kind": "grammar",
                    "explanation": "Pasado simple irregular.",
                }
            ],
        }
    )

    def reply(system: str) -> Sequence[str] | None:
        if system.startswith(NOTES_PROMPT):
            return None  # still thinking when the api stops
        if "corrections as JSON" in system:
            return [correction]
        return ["That sounds exciting!", " How did it go?"]

    saved_folder = tmp_path / "learning"
    async with FakeLlm(reply) as llm:
        app = create_app(_local(tmp_path, keyring=False, llm_base_url=llm.url))
        server = uvicorn.Server(uvicorn.Config(app, lifespan="on", log_config=None))
        # Bound and listening before uvicorn starts: calls wait in the backlog until it serves.
        listening = socket.create_server(("127.0.0.1", 0))
        port = listening.getsockname()[1]
        serving = asyncio.create_task(server.serve(sockets=[listening]))
        try:
            async with asyncio.timeout(TIMEOUT_S):
                async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{port}") as http:
                    saved = await http.put("/v1/notebook", json={"folder": str(saved_folder)})
                    assert saved.status_code == 200, saved.text
                async with connect(f"ws://127.0.0.1:{port}/ws/session") as ws:
                    await ws.send(json.dumps({"type": "session.start", "v": 1}))
                    await _until(ws, {"session.ready"})
                    await ws.send(
                        json.dumps(
                            {
                                "type": "input.text",
                                "v": 1,
                                "text": "Yesterday I goed to an interview.",
                            }
                        )
                    )
                    await _until(ws, {"turn.metrics", "correction"})

                    server.should_exit = True  # SIGTERM
                    closed = await _closed(ws)
                await serving
        finally:
            server.should_exit = True
            await asyncio.wait([serving], timeout=TIMEOUT_S)
            listening.close()

    assert closed.rcvd is not None
    assert closed.rcvd.code == 1012
    [note] = sorted((saved_folder / "sessions").glob("*.md"))
    meta, body = split_front_matter(note.read_text(encoding="utf-8"))
    assert (meta["notes"], meta["notes_attempts"]) == ("pending", 0)
    assert "**You:** Yesterday I goed to an interview." in body
    assert "**Tutor:** That sounds exciting! How did it go?" in body
    assert "Yesterday I went to an interview." in body
    assert not (tmp_path / "notes").exists()  # not diverted to VT_NOTES_DIR
