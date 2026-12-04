"""The learning folder through the real api and real SDKs, against a recording mock: a
conversation ends, its note is saved, the note-taker completes it on the Notes provider and makes
material on the Material provider (spec: "Test layers", integration with testcontainers).

The api is the production app (`start_api`: `create_app`, `build_container`, the real SDK
adapters, a SQLCipher file and the learning folder in `tmp_path`). WireMock imitates each
provider under its own path prefix, answering only its own key, built at run time:

- `/env/v1`: the environment's provider (`VT_LLM_*`), which runs the conversation and, since
  nothing else is assigned, its corrections (Chat Completions);
- `/notes/v1` and `/material/v1`: the Notes and Material tasks' providers (Chat Completions);
- `/notes-anthropic`: a Notes provider on the Messages API.

What each model says lives in `notebook_stubs/`, beside this file: one WireMock mapping per
model call, whose `request` names the prompt it answers and whose `response` is the model's
answer (`jsonBody` for JSON, `body` for text). `Mocked.answers` adds what exists only at run
time (the provider's chat path, its key and model) and streams the answer in the provider's
protocol, as the SDKs ask for it. A mapping that is not a 200 is sent as it is.

The note-taker runs after the socket closes, in the api's own event loop: the tests poll the
folder and `GET /v1/notebook` with a bounded timeout, never a fixed sleep.

No assertion prints a key: a test report is one of the places a key must never reach.
"""

import json
import logging
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any

import anyio
import httpx2
import pytest
import yaml
from fastapi.testclient import TestClient
from pydantic import BaseModel
from starlette.testclient import WebSocketTestSession
from starlette.types import Message

from vt_contracts.llm import LlmSettingsView, LlmTask, ProviderKind, WireProtocol
from vt_contracts.notebook import NotebookView
from vt_contracts.ws import (
    SERVER_EVENT,
    AssistantTextDone,
    ErrorEvent,
    InputText,
    ServerEvent,
    SessionReady,
    SessionStart,
)

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from containers.conftest import StartApi, WireMock

# Built, not literals: secret scanners flag key-like literals.
ENV_KEY = "fake" * 3 + "1101"
NOTES_KEY = "fake" * 3 + "2202"
MATERIAL_KEY = "fake" * 3 + "3303"
NOTES_ANTHROPIC_KEY = "fake" * 3 + "4404"

ENV_MODEL = "m-env"
NOTES_MODEL = "m-notes"
NOTES_ANTHROPIC_MODEL = "m-notes-claude"
MATERIAL_MODEL = "m-material"

STUBS = Path(__file__).with_name("notebook_stubs")

CALLS: Mapping[str, str] = {
    "friendly English conversation partner": "conversation",
    "corrections as JSON": "corrections",
    "You take notes for an English learner": "notes",
    "You plan study material": "plan",
    "You write fill-in-the-blank exercises": "exercises",
    "You write a short guide": "guide",
}
"""Which model call a request is, by a phrase only its system prompt has (`teacher/prompts.py`);
the mappings in `notebook_stubs/` match on the same phrases."""

TURNS = (
    "I have went to the beach on Saturday",
    "The water were very cold but I swimmed a lot",
    "Can you make me a guide to the past simple?",
)

NOTES_MAX_TOKENS = 4096
"""The output budget of every Notes call (`notebook_worker.NOTES_MAX_TOKENS`), as sent on the
wire."""

TURN_TIMEOUT_S = 15.0
NOTES_TIMEOUT_S = 30.0
"""Long enough never to fire on a working note-taker (the close grace for corrections in flight
is 10 s, and every test waits for its corrections first); a broken one fails instead of
hanging."""
POLL_S = 0.1


def _mapping(name: str) -> dict[str, Any]:
    mapping: dict[str, Any] = json.loads((STUBS / f"{name}.json").read_text(encoding="utf-8"))
    return mapping


def _answer(name: str) -> dict[str, Any]:
    """The JSON a mapping in `notebook_stubs/` answers with."""
    answer: dict[str, Any] = _mapping(name)["response"]["jsonBody"]
    return answer


NOTES = _answer("notes")
PLAN_GUIDE = _answer("plan-guide")
PLAN_EXERCISES = _answer("plan-exercises")
EXERCISES = _answer("exercises")
CORRECTION = _answer("corrections")
REPLY: str = _mapping("conversation")["response"]["body"]

# ---------------------------------------------------------------- the mocked providers


@dataclass(frozen=True, slots=True)
class Mocked:
    """A provider WireMock imitates: its preset, where it lives, and the one key it accepts."""

    owner: str
    """The first segment of every path under it (`/<owner>/...`)."""
    name: str
    """Its name in the api's registry."""
    kind: ProviderKind
    protocol: WireProtocol
    root: str
    """The path of the base URL the user enters."""
    key: str = field(repr=False)
    """Out of the repr: pytest prints the arguments of a failing test."""

    def base_url(self, wiremock: WireMock) -> str:
        return f"{wiremock.base_url}{self.root}"

    @property
    def chat_path(self) -> str:
        if self.protocol == "anthropic":
            return f"{self.root}/v1/messages"
        return f"{self.root}/chat/completions"

    def _with_key(self) -> dict[str, Any]:
        if self.protocol == "anthropic":
            return {"X-Api-Key": {"equalTo": self.key}}
        return {"Authorization": {"equalTo": f"Bearer {self.key}"}}

    def answers(self, wiremock: WireMock, name: str, model: str) -> None:
        """Stub the mapping `notebook_stubs/<name>.json` for chat requests to this provider that
        carry its key and ask for `model`: a 200 answer is streamed in the provider's protocol,
        anything else is sent as it is."""
        mapping = _mapping(name)
        request = {
            **mapping["request"],
            "urlPath": self.chat_path,
            "headers": self._with_key(),
            "bodyPatterns": [
                *mapping["request"].get("bodyPatterns", []),
                {"matchesJsonPath": {"expression": "$.model", "equalTo": model}},
            ],
        }
        response: dict[str, Any] = mapping["response"]
        if response.get("status", 200) == httpx2.codes.OK:
            text = response["body"] if "body" in response else json.dumps(response["jsonBody"])
            stream = (
                _anthropic_stream(model, text)
                if self.protocol == "anthropic"
                else _sse(model, text)
            )
            response = {
                "status": 200,
                "headers": {"Content-Type": "text/event-stream"},
                "body": stream,
            }
        wiremock.stub({"priority": 5, "request": request, "response": response})


ENV = Mocked(
    "env", "OpenAI-compatible (environment)", "openai_compatible", "openai", "/env/v1", ENV_KEY
)
NOTES_PROVIDER = Mocked(
    "notes", "Notes (mock)", "openai_compatible", "openai", "/notes/v1", NOTES_KEY
)
MATERIAL_PROVIDER = Mocked(
    "material", "Material (mock)", "openai_compatible", "openai", "/material/v1", MATERIAL_KEY
)
NOTES_ANTHROPIC = Mocked(
    "notes-anthropic",
    "Notes on Claude (mock)",
    "anthropic_compatible",
    "anthropic",
    "/notes-anthropic",
    NOTES_ANTHROPIC_KEY,
)
KEYS: Mapping[str, str] = {
    mocked.key: mocked.owner for mocked in (ENV, NOTES_PROVIDER, MATERIAL_PROVIDER, NOTES_ANTHROPIC)
}
"""Every key in play, and whose it is."""


def _sse(model: str, text: str) -> str:
    """A Chat Completions stream: `text` in two chunks."""
    half = len(text) // 2
    chunks = [
        {
            "id": "c",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": model,
            "choices": [{"index": 0, "delta": {"content": part}, "finish_reason": None}],
        }
        for part in (text[:half], text[half:])
    ]
    return "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"


def _anthropic_stream(model: str, text: str) -> str:
    """A Messages API stream with one text block."""
    message: dict[str, Any] = {
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": model,
        "stop_reason": None,
        "stop_sequence": None,
        "usage": {"input_tokens": 10, "output_tokens": 1},
    }
    events: list[tuple[str, dict[str, Any]]] = [
        ("message_start", {"type": "message_start", "message": message}),
        (
            "content_block_start",
            {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""},
            },
        ),
        (
            "content_block_delta",
            {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text},
            },
        ),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        (
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                "usage": {"output_tokens": 8},
            },
        ),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {name}\ndata: {json.dumps(data)}\n\n" for name, data in events)


def _conversation_on_env(wiremock: WireMock) -> None:
    """The environment's provider answers the conversation and its corrections."""
    ENV.answers(wiremock, "conversation", ENV_MODEL)
    ENV.answers(wiremock, "corrections", ENV_MODEL)


# ---------------------------------------------------------------- what the mock received


@dataclass(frozen=True, slots=True)
class Seen:
    """One request WireMock received, and its answer."""

    method: str
    path: str
    body: str
    status: int

    @property
    def call(self) -> str | None:
        """Which model call it was, by its system prompt; `None` when it is not one."""
        return next((call for phrase, call in CALLS.items() if phrase in self.body), None)

    @property
    def model(self) -> str | None:
        model: str | None = json.loads(self.body).get("model") if self.body else None
        return model

    @property
    def system(self) -> str:
        """The system prompt, on either protocol."""
        request = json.loads(self.body)
        if "system" in request:  # Messages API
            system = request["system"]
            return system if isinstance(system, str) else "".join(b["text"] for b in system)
        contents = [m["content"] for m in request["messages"] if m["role"] == "system"]
        return "".join(contents)


def _journal(wiremock: WireMock) -> list[Seen]:
    return [
        Seen(
            method=entry["request"]["method"],
            path=entry["request"]["url"].split("?", 1)[0],
            body=entry["request"].get("body", ""),
            status=entry["response"]["status"],
        )
        for entry in wiremock.requests()
    ]


def _calls(wiremock: WireMock) -> list[tuple[str | None, str, str | None, int]]:
    """Every model call, oldest first: (which call, path, model, status)."""
    return [
        (seen.call, seen.path, seen.model, seen.status)
        for seen in _journal(wiremock)
        if seen.method == "POST" and seen.call is not None
    ]


# ---------------------------------------------------------------- the api


def _kind(event: ServerEvent) -> str:
    """`error:<code>` for errors, the event type otherwise."""
    return f"error:{event.code}" if isinstance(event, ErrorEvent) else event.type


class Conversation:
    """A `/ws/session` client that keeps every event it receives."""

    def __init__(self, ws: WebSocketTestSession) -> None:
        self._ws = ws
        self.events: list[ServerEvent] = []

    def send(self, event: BaseModel) -> None:
        self._ws.send_text(event.model_dump_json())

    def _receive(self, timeout_s: float) -> bool:
        """One more frame, if one comes within `timeout_s`. The test client's own `receive`
        waits forever, so a missing event would hang the run instead of failing the test."""
        frames = self._ws._send_rx

        async def receive() -> Message | None:
            with anyio.move_on_after(timeout_s):
                return await frames.receive()
            return None

        message = self._ws.portal.call(receive)
        if message is None:
            return False
        if message["type"] == "websocket.close":
            pytest.fail(f"The api closed the session; it had sent {self.kinds()}")
        self.events.append(SERVER_EVENT.validate_json(message["text"]))  # no voice: text only
        return True

    def until(self, done: Callable[[Sequence[ServerEvent]], bool], what: str) -> None:
        deadline = time.monotonic() + TURN_TIMEOUT_S
        while not done(self.events):
            left = deadline - time.monotonic()
            if left <= 0 or not self._receive(left):
                pytest.fail(f"No {what} within {TURN_TIMEOUT_S} s; the api sent {self.kinds()}")

    def turn(self, text: str) -> list[ServerEvent]:
        """Type `text`; this turn's events, up to its reply's metrics and its correction (so no
        correction is still in flight when the conversation ends)."""
        start = len(self.events)
        self.send(InputText(text=text))
        until = {"turn.metrics", "correction"}
        self.until(lambda events: until <= {_kind(e) for e in events[start:]}, str(sorted(until)))
        return self.events[start:]

    def kinds(self) -> list[str]:
        return [_kind(event) for event in self.events]

    @property
    def ready(self) -> SessionReady:
        ready = self.events[0]
        assert isinstance(ready, SessionReady)
        return ready


class Api:
    """The real api over HTTP and WebSocket."""

    def __init__(self, client: TestClient, wiremock: WireMock) -> None:
        self.client = client
        self._wiremock = wiremock

    def register(self, mocked: Mocked) -> str:
        """Register `mocked` with its own key and URL; its id."""
        body = {
            "name": mocked.name,
            "kind": mocked.kind,
            "base_url": mocked.base_url(self._wiremock),
            "api_key": mocked.key,
        }
        view = _view(self.client.post("/v1/llm/providers", json=body))
        return next(provider.id for provider in view.providers if provider.name == mocked.name)

    def assign(self, task: LlmTask, provider_id: str, model: str) -> None:
        body = {"provider_id": provider_id, "model": model}
        _view(self.client.put(f"/v1/llm/tasks/{task}", json=body))

    def notebook(self) -> NotebookView:
        response = self.client.get("/v1/notebook")
        assert response.status_code == httpx2.codes.OK, response.text
        return NotebookView.model_validate_json(response.content)

    @contextmanager
    def conversation(self) -> Iterator[Conversation]:
        """A started session: `session.start` sent, `session.ready` received. It ends as the
        UI ends it: the socket closes, with no `session.end`."""
        with self.client.websocket_connect("/ws/session") as ws:
            session = Conversation(ws)
            session.send(SessionStart())
            session.until(lambda events: len(events) > 0, "session.ready")
            yield session
            ws.close(1000)


def _view(response: httpx2.Response) -> LlmSettingsView:
    assert response.status_code == httpx2.codes.OK, response.text
    return LlmSettingsView.model_validate_json(response.content)


def _start(start_api: StartApi, wiremock: WireMock) -> Api:
    """The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the
    mock: nothing it calls leaves the test. Called again in the same test, it starts a new app
    on the same database and learning folder."""
    client = start_api(
        {
            "VT_LLM_PROVIDER": ENV.kind,
            "VT_LLM_BASE_URL": ENV.base_url(wiremock),
            "VT_LLM_MODEL": ENV_MODEL,
            "VT_LLM_API_KEY": ENV.key,
            "VT_STT_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_TTS_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_STT_GPU_BASE_URL": f"{wiremock.base_url}/speech-gpu/v1",
        }
    )
    return Api(client, wiremock)


# ---------------------------------------------------------------- the learning folder


def _front_matter(path: Path) -> tuple[dict[str, Any], str]:
    """A Markdown file's front matter and body."""
    text = path.read_text(encoding="utf-8")
    assert text.startswith("---\n"), f"{path.name} has no front matter"
    _, head, body = text.split("---\n", 2)
    meta: dict[str, Any] = yaml.safe_load(head)
    return meta, body


def _notes(folder: Path) -> list[Path]:
    """The session notes, by name."""
    sessions = folder / "sessions"
    if not sessions.is_dir():
        return []
    return sorted(path for path in sessions.glob("*.md") if not path.name.startswith("."))


def _state(folder: Path) -> dict[str, Any]:
    state: dict[str, Any] = json.loads((folder / ".tutor" / "state.json").read_text("utf-8"))
    return state


def _files(folder: Path) -> list[str]:
    """Every file in the folder, relative, sorted (`.tutor/` included, temporary files left
    out)."""
    return sorted(
        str(path.relative_to(folder))
        for path in folder.rglob("*")
        if path.is_file() and not path.name.startswith(".")
    )


def _keys_in_folder(folder: Path) -> list[tuple[str, str]]:
    """(file, whose key) for every key found in any file of the folder, `.tutor/` included."""
    return [
        (str(path.relative_to(folder)), whose)
        for path in folder.rglob("*")
        if path.is_file()
        for key, whose in KEYS.items()
        if key in path.read_text(encoding="utf-8", errors="replace")
    ]


def _eventually[T](check: Callable[[], T | None], what: str, diagnose: Callable[[], object]) -> T:
    """`check()` once it is not `None`; fails after `NOTES_TIMEOUT_S` with `diagnose()`."""
    deadline = time.monotonic() + NOTES_TIMEOUT_S
    while (result := check()) is None:
        if time.monotonic() > deadline:
            pytest.fail(f"No {what} within {NOTES_TIMEOUT_S} s: {diagnose()}")
        time.sleep(POLL_S)
    return result


def _diagnose(api: Api, wiremock: WireMock) -> Callable[[], object]:
    """What a timeout reports: the notebook's status, the folder and the model calls (no
    keys: the view redacts them, and the calls are kinds and paths)."""

    def diagnose() -> object:
        view = api.notebook()
        return {
            "view": view.model_dump(),
            "files": _files(Path(view.folder)),
            "calls": _calls(wiremock),
        }

    return diagnose


def _settled(api: Api, folder: Path, *, notes: int, material: Sequence[str]) -> NotebookView | None:
    """The view, once `notes` session notes are done, every file in `material` exists and no
    request is left; `None` before. (A request is removed from `state.json` only after its file
    is written: with the file there and no request left, its pass has finished.)"""
    written = _notes(folder)
    if len(written) != notes or any(_front_matter(note)[0]["notes"] != "done" for note in written):
        return None
    if not all((folder / path).is_file() for path in material):
        return None
    view = api.notebook()
    return view if view.pending_notes == 0 and view.pending_requests == 0 else None


# ---------------------------------------------------------------- tests

GUIDE_FILE = "guides/grammar/the-past-simple.md"
"""Where the guide the learner asks for lands: `guides/<slug(category)>/<slug(title)>.md`."""


def _conversation_to_note(api: Api, wiremock: WireMock, notes_on: Mocked, notes_model: str) -> Path:
    """Hold a three-turn conversation, close it, and wait until its note is complete and the
    guide the learner asked for is made. Checks what every Notes provider must give; returns
    the folder."""
    folder = Path(api.notebook().folder)
    with api.conversation() as session:
        replies = [
            event.text
            for text in TURNS
            for event in session.turn(text)
            if isinstance(event, AssistantTextDone)
        ]
    assert replies == [REPLY] * len(TURNS)
    assert (session.ready.provider, session.ready.model) == (ENV.name, ENV_MODEL)

    view = _eventually(
        lambda: _settled(api, folder, notes=1, material=[GUIDE_FILE]),
        "completed note and requested guide",
        _diagnose(api, wiremock),
    )

    # Each call reached its own task's provider, with that task's model: the conversation and
    # its corrections only the environment's, the notes only Notes', the material only
    # Material's. Each stub also required its provider's own key.
    calls = _calls(wiremock)
    assert sorted(calls, key=str) == sorted(
        [
            *[("conversation", "/env/v1/chat/completions", ENV_MODEL, 200)] * len(TURNS),
            *[("corrections", "/env/v1/chat/completions", ENV_MODEL, 200)] * len(TURNS),
            ("notes", notes_on.chat_path, notes_model, 200),
            ("plan", "/material/v1/chat/completions", MATERIAL_MODEL, 200),
            ("guide", "/material/v1/chat/completions", MATERIAL_MODEL, 200),
        ],
        key=str,
    )
    # The note-taker ran after the conversation, never during a turn.
    assert [call for call, *_ in calls][-3:] == ["notes", "plan", "guide"]
    # The Notes model read the whole conversation, corrections included.
    [notes_request] = [
        seen for seen in _journal(wiremock) if seen.call == "notes" and seen.method == "POST"
    ]
    assert all(text in notes_request.body for text in TURNS)
    assert CORRECTION["corrected"] in notes_request.body

    # The session note: written by the code, then completed by the Notes pass.
    [note] = _notes(folder)
    meta, body = _front_matter(note)
    assert meta["type"] == "session"
    assert (meta["notes"], meta["notes_attempts"], meta["notes_error"]) == ("done", 0, None)
    assert (meta["title"], meta["summary"]) == (NOTES["title"], NOTES["summary"])
    assert meta["topic"] == "beach-holidays"
    assert [mistake["key"] for mistake in meta["mistakes"]] == ["past-simple-irregular"]
    assert meta["vocabulary"][0]["term"] == "sunburnt"
    assert meta["requests"] == NOTES["requests"]
    assert body.startswith("\n## Conversation\n\n")
    for text in TURNS:
        assert f"**You:** {text}\n" in body
    assert body.count(f"**Tutor:** {REPLY}\n") == len(TURNS)
    assert body.count(f"> **Correction:** {CORRECTION['corrected']}\n") == len(TURNS)

    # progress.md: created on first use, with the pass's goal, focus and advice.
    progress, _ = _front_matter(folder / "progress.md")
    assert progress["type"] == "progress"
    assert [(goal["id"], goal["title"], goal["status"]) for goal in progress["goals"]] == [
        ("g1", "Tell a story in the past", "active")
    ]
    assert progress["focus"] == NOTES["progress"]["focus"]
    assert progress["advice"] == NOTES["progress"]["advice"]

    # The guide the learner asked for during the conversation.
    guide, guide_body = _front_matter(folder / GUIDE_FILE)
    assert (guide["type"], guide["title"], guide["category"]) == (
        "guide",
        PLAN_GUIDE["title"],
        PLAN_GUIDE["category"],
    )
    assert guide["request"] == "a guide to the past simple"
    assert "## Irregular verbs" in guide_body
    state = _state(folder)
    assert [(created["path"], created["kind"]) for created in state["created"]] == [
        (GUIDE_FILE, "guide")
    ]
    assert (state["requests"], state["failed"]) == ([], [])

    assert (view.pending_notes, view.pending_requests, view.failed_requests) == (0, 0, [])
    assert view.last_error is None
    assert view.state_rebuilt is False
    assert _keys_in_folder(folder) == []
    return folder


@pytest.mark.containers
def test_conversation_to_note_through_real_providers(
    wiremock: WireMock, start_api: StartApi
) -> None:
    """Notes and Material on their own providers, registered and assigned through the REST
    API. A three-turn conversation closes; its note is completed on the Notes provider, the
    guide the learner asked for is made on the Material provider, and `progress.md` exists.
    The next conversation's tutor remembers it."""
    _conversation_on_env(wiremock)
    NOTES_PROVIDER.answers(wiremock, "notes", NOTES_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "plan-guide", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "guide", MATERIAL_MODEL)
    api = _start(start_api, wiremock)
    api.assign("notes", api.register(NOTES_PROVIDER), NOTES_MODEL)
    api.assign("material", api.register(MATERIAL_PROVIDER), MATERIAL_MODEL)

    folder = _conversation_to_note(api, wiremock, NOTES_PROVIDER, NOTES_MODEL)
    # On Chat Completions the note-taker leaves the output limit to the provider: OpenAI's
    # reasoning models refuse `max_tokens`, and a local server may count it against a small
    # context. (Only the Messages API, which needs a limit, gets the task's budget.)
    note_taker = [
        (seen.call, json.loads(seen.body).get("max_tokens", "no limit"))
        for seen in _journal(wiremock)
        if seen.call in {"notes", "plan", "guide"}
    ]
    assert sorted(note_taker, key=str) == [
        ("guide", "no limit"),
        ("notes", "no limit"),
        ("plan", "no limit"),
    ]

    # The next conversation starts with the learner's memory in the tutor's prompt.
    calls_before = len(_journal(wiremock))
    with api.conversation() as session:
        session.turn(TURNS[0])
    [system] = [
        seen.system
        for seen in _journal(wiremock)[calls_before:]
        if seen.call == "conversation" and seen.method == "POST"
    ]
    assert "Tell a story in the past" in system
    assert NOTES["progress"]["focus"] in system
    assert "Irregular past simple (1 session)" in system
    assert NOTES["summary"] in system
    # Its own note is completed too before the api stops (the same answer asks for the guide
    # again: asking again means the learner wants it).
    _eventually(
        lambda: _settled(
            api, folder, notes=2, material=[GUIDE_FILE, "guides/grammar/the-past-simple-2.md"]
        ),
        "second completed note",
        _diagnose(api, wiremock),
    )


@pytest.mark.containers
def test_material_request_via_api_reaches_material_provider(
    wiremock: WireMock, start_api: StartApi
) -> None:
    """`POST /v1/notebook/requests` queues the request; the note-taker plans it, then writes the
    exercises, both on the Material provider, and `exercises/<key>.md` appears. Nothing else is
    asked of any model."""
    MATERIAL_PROVIDER.answers(wiremock, "plan-exercises", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "exercises", MATERIAL_MODEL)
    api = _start(start_api, wiremock)
    api.assign("material", api.register(MATERIAL_PROVIDER), MATERIAL_MODEL)
    folder = Path(api.notebook().folder)
    request = "Exercises on phrasal verbs, please"

    queued = api.client.post("/v1/notebook/requests", json={"text": request})

    assert queued.status_code == httpx2.codes.ACCEPTED, queued.text
    NotebookView.model_validate_json(queued.content)
    exercises_file = f"exercises/{PLAN_EXERCISES['key']}.md"
    view = _eventually(
        lambda: _settled(api, folder, notes=0, material=[exercises_file]),
        "requested exercises",
        _diagnose(api, wiremock),
    )
    assert _calls(wiremock) == [
        ("plan", "/material/v1/chat/completions", MATERIAL_MODEL, 200),
        ("exercises", "/material/v1/chat/completions", MATERIAL_MODEL, 200),
    ]
    plan_request, exercises_request = [
        seen for seen in _journal(wiremock) if seen.call in {"plan", "exercises"}
    ]
    assert request in plan_request.body
    assert request in exercises_request.body

    meta, body = _front_matter(folder / exercises_file)
    assert meta["type"] == "exercises"
    assert "## Set 1 · " in body
    items = EXERCISES["items"]
    for number, item in enumerate(items, start=1):
        assert f"{number}. {item['prompt']}\n" in body
    assert body.count("> [!success]- Solution") == len(items)
    state = _state(folder)
    assert [(created["path"], created["kind"]) for created in state["created"]] == [
        (exercises_file, "exercises")
    ]
    assert [(item["path"], item["prompt"]) for item in state["items"]] == [
        (exercises_file, item["prompt"]) for item in items
    ]
    assert (state["requests"], state["failed"]) == ([], [])
    assert (view.pending_requests, view.failed_requests, view.last_error) == (0, [], None)
    # No session note (there was no conversation) and no progress.md (no Notes pass).
    assert _files(folder) == [".tutor/state.json", exercises_file]


@pytest.mark.containers
def test_notes_over_anthropic_protocol(wiremock: WireMock, start_api: StartApi) -> None:
    """The first test with the Notes task on a Messages API provider: the note is completed
    the same way, and the request asks for the Notes pass's own output budget
    (`NOTES_MAX_TOKENS`), not the adapter's 1024-token default, which cuts a long note's JSON."""
    _conversation_on_env(wiremock)
    NOTES_ANTHROPIC.answers(wiremock, "notes", NOTES_ANTHROPIC_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "plan-guide", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "guide", MATERIAL_MODEL)
    api = _start(start_api, wiremock)
    api.assign("notes", api.register(NOTES_ANTHROPIC), NOTES_ANTHROPIC_MODEL)
    api.assign("material", api.register(MATERIAL_PROVIDER), MATERIAL_MODEL)

    _conversation_to_note(api, wiremock, NOTES_ANTHROPIC, NOTES_ANTHROPIC_MODEL)

    [notes_request] = [seen for seen in _journal(wiremock) if seen.call == "notes"]
    assert notes_request.path == "/notes-anthropic/v1/messages"
    assert "You take notes for an English learner" in notes_request.system
    assert json.loads(notes_request.body)["max_tokens"] == NOTES_MAX_TOKENS


@pytest.mark.containers
def test_failing_notes_provider_keeps_note_pending_until_restart(
    wiremock: WireMock, start_api: StartApi, caplog: pytest.LogCaptureFixture
) -> None:
    """The Notes provider answers 500, repeating the key it was sent. The note stays pending
    with the error, keyless, and the conversation is not lost. A restart on the same folder and
    database, with the provider fixed, completes it."""
    caplog.set_level(logging.DEBUG)
    _conversation_on_env(wiremock)
    NOTES_PROVIDER.answers(wiremock, "notes-fails", NOTES_MODEL)
    api = _start(start_api, wiremock)
    api.assign("notes", api.register(NOTES_PROVIDER), NOTES_MODEL)
    api.assign("material", api.register(MATERIAL_PROVIDER), MATERIAL_MODEL)
    folder = Path(api.notebook().folder)

    with api.conversation() as session:
        session.turn(TURNS[0])

    def failed_once() -> dict[str, Any] | None:
        notes = _notes(folder)
        meta = _front_matter(notes[0])[0] if notes else None
        return meta if meta is not None and meta["notes_attempts"] >= 1 else None

    meta = _eventually(failed_once, "failed Notes pass", _diagnose(api, wiremock))
    [note] = _notes(folder)
    assert (meta["notes"], meta["notes_attempts"]) == ("pending", 1)
    notes_error: str = meta["notes_error"]
    assert "500" in notes_error
    assert "[API key]" in notes_error  # the provider's words reached the note, key replaced
    assert "title" not in meta
    _, body = _front_matter(note)
    assert f"**You:** {TURNS[0]}\n" in body  # the conversation is on disk all the same
    view = api.notebook()
    assert view.pending_notes == 1
    assert view.last_error is not None
    assert "[API key]" in view.last_error
    notes_calls = [call for call in _calls(wiremock) if call[0] == "notes"]
    assert notes_calls == [("notes", "/notes/v1/chat/completions", NOTES_MODEL, 500)]
    assert _keys_in_folder(folder) == []
    first_view = view.model_dump_json()

    # Restart: this app stops; a new one opens the same database (the providers and tasks are
    # saved there) and the same folder, with the provider fixed.
    api.client.__exit__(None, None, None)
    wiremock.reset()
    NOTES_PROVIDER.answers(wiremock, "notes", NOTES_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "plan-guide", MATERIAL_MODEL)  # the answer asks for it
    MATERIAL_PROVIDER.answers(wiremock, "guide", MATERIAL_MODEL)
    restarted = _start(start_api, wiremock)

    view = _eventually(
        lambda: _settled(restarted, folder, notes=1, material=[GUIDE_FILE]),
        "note completed after the restart",
        _diagnose(restarted, wiremock),
    )
    assert [note] == _notes(folder)
    meta, after = _front_matter(note)
    assert (meta["notes"], meta["notes_error"], meta["title"]) == ("done", None, NOTES["title"])
    assert meta["notes_attempts"] == 1  # the failed attempt stays counted
    assert after == body  # the transcript is never rewritten
    assert (folder / "progress.md").is_file()
    notes_calls = [call for call in _calls(wiremock) if call[0] == "notes"]
    assert notes_calls == [("notes", "/notes/v1/chat/completions", NOTES_MODEL, 200)]
    assert not any(call[0] in {"conversation", "corrections"} for call in _calls(wiremock))
    assert (view.pending_notes, view.pending_requests, view.last_error) == (0, 0, None)
    assert _keys_in_folder(folder) == []

    places = {
        "first view": first_view,
        "view after the restart": restarted.notebook().model_dump_json(),
        **{
            f"log record {index}: {record.name} {record.levelname}": caplog.handler.format(record)
            for index, record in enumerate(caplog.records)
        },
    }
    leaks = [
        (place, whose)
        for place, text in places.items()
        for key, whose in KEYS.items()
        if key in text
    ]
    assert leaks == []
    assert any("[API key]" in record.getMessage() for record in caplog.records)
