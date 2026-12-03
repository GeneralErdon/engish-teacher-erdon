"""The library's "Check answers" through the real api and real SDKs, against a recording mock
(spec: "Exercises in reading mode", "The note-taker: check jobs" and "Test layers",
integration with testcontainers).

The api is the production app (`start_api`: `create_app`, `build_container`, the real SDK
adapters, a SQLCipher file and the learning folder in `tmp_path`). The exercise file is made
the way the note-taker makes one: a material request on the Material provider, so the file and
its records in `.tutor/state.json` are the agent's own. The learner then fills blanks through
`PUT /v1/library/file` and presses "Check answers" (`POST /v1/library/check`): exact answers
are graded at once, the rest go to the note-taker's check job on the Notes provider.

WireMock imitates each provider under its own path prefix, answering only its own key, built
at run time:

- `/env/v1`: the environment's provider (`VT_LLM_*`), which nothing here should call;
- `/notes/v1` and `/material/v1`: the Notes and Material tasks' providers (Chat Completions);
- `/notes-anthropic`: a Notes provider on the Messages API.

What each model says lives in `notebook_stubs/`, beside this file (see `test_notebook_flow.py`
for the format): `check.json` judges the answers, `check-fails.json` is a 500 that repeats the
key it was sent, `check-not-json.json` is an answer that is not valid JSON.

The check job runs in the api's own event loop: the tests poll `GET /v1/library/file` with a
bounded timeout, never a fixed sleep. No assertion prints a key.
"""

import json
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal

import httpx2
import pytest
from fastapi.testclient import TestClient

from vt_contracts.library import LibraryFile
from vt_contracts.llm import LlmSettingsView, LlmTask, ProviderKind, WireProtocol
from vt_contracts.notebook import NotebookView

if TYPE_CHECKING:  # fixture types only: test modules do not import each other at run time
    from containers.conftest import StartApi, WireMock

# Built, not literals: secret scanners flag key-like literals. The same providers as
# `test_notebook_flow.py`, with the same keys.
ENV_KEY = "fake" * 3 + "1101"
NOTES_KEY = "fake" * 3 + "2202"
MATERIAL_KEY = "fake" * 3 + "3303"
NOTES_ANTHROPIC_KEY = "fake" * 3 + "4404"

ENV_MODEL = "m-env"
NOTES_MODEL = "m-notes"
NOTES_ANTHROPIC_MODEL = "m-notes-claude"
MATERIAL_MODEL = "m-material"

LEARNER_LEVEL = "A2"
LEARNER_L1 = "pt"
"""Not the defaults (B1, `es`): the check prompt must carry the learner's own profile."""

STUBS = Path(__file__).with_name("notebook_stubs")

CALLS: Mapping[str, str] = {
    "You check an English learner": "check",
    "You plan study material": "plan",
    "You write fill-in-the-blank exercises": "exercises",
    "friendly English conversation partner": "conversation",
    "You take notes for an English learner": "notes",
}
"""Which model call a request is, by a phrase only its system prompt has (`teacher/prompts.py`);
the mappings in `notebook_stubs/` match on the same phrases."""

NOTES_MAX_TOKENS = 4096
"""The output budget of every Notes call, the check included, as the Messages API sends it."""

CHECK_DELAY_MS = 1500
"""How long the Notes model takes to judge: long enough that the check is still pending when
the api answers, and when the learner reads or edits the file meanwhile."""
EDIT_DELAY_MS = 4000
"""The slower model of the test that edits the file while the check runs."""

TIMEOUT_S = 30.0
POLL_S = 0.1


def _mapping(name: str) -> dict[str, Any]:
    mapping: dict[str, Any] = json.loads((STUBS / f"{name}.json").read_text(encoding="utf-8"))
    return mapping


def _answer(name: str) -> dict[str, Any]:
    answer: dict[str, Any] = _mapping(name)["response"]["jsonBody"]
    return answer


PLAN_EXERCISES = _answer("plan-exercises")
EXERCISES = _answer("exercises")
CHECK = _answer("check")

KEY: str = PLAN_EXERCISES["key"]
EXERCISES_FILE = f"exercises/{KEY}.md"
ITEMS: list[dict[str, Any]] = EXERCISES["items"]
BLANK = "____"
IDS = [f"{KEY}/1/{number}" for number in range(1, len(ITEMS) + 1)]
"""`<key>/<set>/<number>`: the agent's record ids, one set."""
WHY = {verdict["item"]: verdict["explanation"] for verdict in CHECK["verdicts"]}

# What the learner writes in the blanks: two exact answers (an accepted answer other than the
# first, and different case), one right answer the file does not list, and one wrong answer.
# Item 5 stays blank.
TURN_OFF = (1, "turn off")
GET_UP = (2, "Get up")
TAKE_CARE_OF = (3, "take care of")
GIVED_UP = (4, "gived up")
ANSWERS = dict([TURN_OFF, GET_UP, TAKE_CARE_OF, GIVED_UP])

# ---------------------------------------------------------------- the mocked providers


@dataclass(frozen=True, slots=True)
class Mocked:
    """A provider WireMock imitates: its preset, where it lives, and the one key it accepts."""

    owner: str
    name: str
    kind: ProviderKind
    protocol: WireProtocol
    root: str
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

    def answers(self, wiremock: WireMock, name: str, model: str, *, delay_ms: int = 0) -> None:
        """Stub the mapping `notebook_stubs/<name>.json` for chat requests to this provider that
        carry its key and ask for `model`, answered after `delay_ms`: a 200 answer is streamed
        in the provider's protocol, anything else is sent as it is."""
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
        if delay_ms:
            response = {**response, "fixedDelayMilliseconds": delay_ms}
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

NOTES_MODELS: Mapping[str, str] = {
    NOTES_PROVIDER.owner: NOTES_MODEL,
    NOTES_ANTHROPIC.owner: NOTES_ANTHROPIC_MODEL,
}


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
    def json(self) -> dict[str, Any]:
        request: dict[str, Any] = json.loads(self.body)
        return request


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


def _calls(wiremock: WireMock) -> list[tuple[str | None, str, int]]:
    """Every model call, oldest first: (which call, path, status)."""
    return [
        (seen.call, seen.path, seen.status)
        for seen in _journal(wiremock)
        if seen.method == "POST" and seen.call is not None
    ]


def _check_requests(wiremock: WireMock) -> list[Seen]:
    return [seen for seen in _journal(wiremock) if seen.call == "check"]


# ---------------------------------------------------------------- the api


class Api:
    """The real api over HTTP."""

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
        view = _settings(self.client.post("/v1/llm/providers", json=body))
        return next(provider.id for provider in view.providers if provider.name == mocked.name)

    def assign(self, task: LlmTask, mocked: Mocked, model: str) -> None:
        body = {"provider_id": self.register(mocked), "model": model}
        _settings(self.client.put(f"/v1/llm/tasks/{task}", json=body))

    def notebook(self) -> NotebookView:
        response = self.client.get("/v1/notebook")
        assert response.status_code == httpx2.codes.OK, response.text
        return NotebookView.model_validate_json(response.content)

    def file(self, path: str = EXERCISES_FILE) -> LibraryFile:
        response = self.client.get("/v1/library/file", params={"path": path})
        assert response.status_code == httpx2.codes.OK, response.text
        return LibraryFile.model_validate_json(response.content)

    def put(self, text: str, version: str | None, path: str = EXERCISES_FILE) -> httpx2.Response:
        return self.client.put(
            "/v1/library/file", json={"path": path, "text": text, "version": version}
        )

    def write(self, text: str, version: str | None) -> LibraryFile:
        """`PUT` the exercise file over `version`, as the learner's editor does."""
        response = self.put(text, version)
        assert response.status_code == httpx2.codes.OK, response.text
        return LibraryFile.model_validate_json(response.content)

    def check(self, path: str = EXERCISES_FILE) -> LibraryFile:
        """Press "Check answers"."""
        response = self.client.post("/v1/library/check", json={"path": path})
        assert response.status_code == httpx2.codes.ACCEPTED, response.text
        return LibraryFile.model_validate_json(response.content)


def _settings(response: httpx2.Response) -> LlmSettingsView:
    assert response.status_code == httpx2.codes.OK, response.text
    return LlmSettingsView.model_validate_json(response.content)


def _start(start_api: StartApi, wiremock: WireMock, notes_on: Mocked) -> Api:
    """The api, with the environment's provider (`VT_LLM_*`) and the speech servers on the
    mock, Material on its own provider and Notes on `notes_on`."""
    client = start_api(
        {
            "VT_LLM_PROVIDER": ENV.kind,
            "VT_LLM_BASE_URL": ENV.base_url(wiremock),
            "VT_LLM_MODEL": ENV_MODEL,
            "VT_LLM_API_KEY": ENV.key,
            "VT_STT_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_TTS_BASE_URL": f"{wiremock.base_url}/speech/v1",
            "VT_STT_GPU_BASE_URL": f"{wiremock.base_url}/speech-gpu/v1",
            "VT_LEARNER_LEVEL": LEARNER_LEVEL,
            "VT_LEARNER_L1": LEARNER_L1,
        }
    )
    api = Api(client, wiremock)
    api.assign("material", MATERIAL_PROVIDER, MATERIAL_MODEL)
    api.assign("notes", notes_on, NOTES_MODELS[notes_on.owner])
    return api


# ---------------------------------------------------------------- the learning folder


def _eventually[T](check: Callable[[], T | None], what: str, diagnose: Callable[[], object]) -> T:
    """`check()` once it is not `None`; fails after `TIMEOUT_S` with `diagnose()`."""
    deadline = time.monotonic() + TIMEOUT_S
    while (result := check()) is None:
        if time.monotonic() > deadline:
            pytest.fail(f"No {what} within {TIMEOUT_S} s: {diagnose()}")
        time.sleep(POLL_S)
    return result


def _diagnose(api: Api, wiremock: WireMock) -> Callable[[], object]:
    """What a timeout reports: the notebook's status, the file's and the model calls (no keys:
    the views redact them, and the calls are kinds and paths)."""

    def diagnose() -> object:
        view = api.notebook()
        exercises = Path(view.folder) / EXERCISES_FILE
        library = api.file().model_dump(exclude={"text"}) if exercises.is_file() else None
        return {"view": view.model_dump(), "file": library, "calls": _calls(wiremock)}

    return diagnose


def _state_verdicts(folder: Path) -> dict[str, str | None]:
    """The agent's records of the exercise file, `.tutor/state.json` as on disk: id → verdict."""
    state = json.loads((folder / ".tutor" / "state.json").read_text(encoding="utf-8"))
    return {
        item["id"]: item["verdict"] for item in state["items"] if item["path"] == EXERCISES_FILE
    }


def _view_verdicts(view: LibraryFile) -> dict[str, str | None]:
    return {item.id: item.verdict for item in view.items}


def _verdicts(**judged: Literal["right", "wrong"]) -> dict[str, str | None]:
    """Every item's verdict: the ones given by number (`n3="right"`), `None` for the rest."""
    return {item_id: judged.get(f"n{item_id.rsplit('/', 1)[1]}") for item_id in IDS}


def _keys_in(texts: Mapping[str, str]) -> list[tuple[str, str]]:
    return [
        (place, whose)
        for place, text in texts.items()
        for key, whose in KEYS.items()
        if key in text
    ]


def _keys_in_folder(folder: Path) -> list[tuple[str, str]]:
    """(file, whose key) for every key found in any file of the folder, `.tutor/` included."""
    return _keys_in(
        {
            str(path.relative_to(folder)): path.read_text(encoding="utf-8", errors="replace")
            for path in folder.rglob("*")
            if path.is_file()
        }
    )


def _make_exercises(api: Api, wiremock: WireMock) -> Path:
    """The note-taker makes `exercises/phrasal-verbs.md` from a material request, on the
    Material provider, and records its items; the folder."""
    folder = Path(api.notebook().folder)
    queued = api.client.post("/v1/notebook/requests", json={"text": "Phrasal verbs, please"})
    assert queued.status_code == httpx2.codes.ACCEPTED, queued.text

    def made() -> NotebookView | None:
        if not (folder / EXERCISES_FILE).is_file():
            return None
        view = api.notebook()
        return view if view.pending_requests == 0 else None

    view = _eventually(made, "exercise file", _diagnose(api, wiremock))
    assert (view.failed_requests, view.last_error) == ([], None)
    assert _state_verdicts(folder) == _verdicts()  # every item recorded, none judged
    return folder


def _item_line(number: int, answer: str | None = None) -> str:
    """Item `number`'s line, its blank filled with `answer` (left blank with `None`)."""
    prompt: str = ITEMS[number - 1]["prompt"]
    return f"{number}. {prompt if answer is None else prompt.replace(BLANK, answer)}\n"


def _replaced(text: str, old: str, new: str) -> str:
    assert text.count(old) == 1, f"{old!r} is not in the file once"
    return text.replace(old, new)


def _filled(text: str, answers: Mapping[int, str]) -> str:
    """`text` with the blanks of these items filled in, as the learner writes them."""
    for number, answer in answers.items():
        text = _replaced(text, _item_line(number), _item_line(number, answer))
    return text


def _verdict_lines(text: str) -> dict[int, str | None]:
    """The line under each item when it is a verdict (`✓`, `✗ …`), stripped; else `None`."""
    lines = text.splitlines()
    found: dict[int, str | None] = {}
    for number in range(1, len(ITEMS) + 1):
        [index] = [i for i, line in enumerate(lines) if line.startswith(f"{number}. ")]
        under = lines[index + 1].strip() if index + 1 < len(lines) else ""
        found[number] = under if under.startswith(("✓", "✗")) else None
    return found


def _without_verdicts(text: str) -> str:
    """`text` with every verdict line taken out: what the learner wrote."""
    return "".join(
        line for line in text.splitlines(keepends=True) if not line.strip().startswith(("✓", "✗"))
    )


def _done(api: Api) -> LibraryFile | None:
    """The file once no check is queued or running for it; `None` before."""
    view = api.file()
    return None if view.checking else view


def _fill_and_check(api: Api) -> tuple[str, LibraryFile]:
    """The learner fills four blanks through the library (two exact answers, two for the model)
    and presses "Check answers": what they wrote, and the `202`."""
    before = api.file()
    assert (before.kind, before.checkable, before.checking, before.check_error) == (
        "exercises",
        0,
        False,
        None,
    )
    written = _filled(before.text, ANSWERS)
    saved = api.write(written, before.version)
    assert saved.text == written
    assert saved.checkable == len(ANSWERS)
    return written, api.check()


# ---------------------------------------------------------------- tests

PROTOCOLS = [
    pytest.param(NOTES_PROVIDER, id="openai"),
    pytest.param(NOTES_ANTHROPIC, id="anthropic"),
]


@pytest.mark.containers
@pytest.mark.parametrize("notes_on", PROTOCOLS)
def test_check_answers_through_the_notes_provider(
    wiremock: WireMock, start_api: StartApi, notes_on: Mocked
) -> None:
    """The learner fills four blanks and presses "Check answers". The two exact answers get `✓`
    in the `202` itself; the other two go to the check job, which asks the Notes model once,
    over its own protocol, and writes its verdicts under the answers it judged: `✓`, and
    `✗ <expected>: <why>`. Pressing again while it checks asks nothing more. The records get
    their verdicts and nothing is left to check."""
    MATERIAL_PROVIDER.answers(wiremock, "plan-exercises", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "exercises", MATERIAL_MODEL)
    model = NOTES_MODELS[notes_on.owner]
    notes_on.answers(wiremock, "check", model, delay_ms=CHECK_DELAY_MS)
    api = _start(start_api, wiremock, notes_on)
    folder = _make_exercises(api, wiremock)

    written, accepted = _fill_and_check(api)

    # Exact answers are graded at once, before the api answers; the rest are queued.
    assert _verdict_lines(accepted.text) == {1: "✓", 2: "✓", 3: None, 4: None, 5: None}
    assert _without_verdicts(accepted.text) == written
    assert _view_verdicts(accepted) == _verdicts(n1="right", n2="right")
    assert _state_verdicts(folder) == _verdicts(n1="right", n2="right")
    assert (accepted.checkable, accepted.checking, accepted.check_error) == (2, True, None)
    # Pressing again while the model judges: nothing new is graded, and nothing is asked twice.
    again = api.check()
    assert again.text == accepted.text
    assert (again.checkable, again.checking) == (2, True)

    done = _eventually(lambda: _done(api), "finished check", _diagnose(api, wiremock))

    why = WHY[IDS[3]]
    assert _verdict_lines(done.text) == {
        1: "✓",
        2: "✓",
        3: "✓",
        4: f"✗ {ITEMS[3]['answers'][0]}: {why}",
        5: None,  # never filled: the model's verdict for it is not written
    }
    assert _without_verdicts(done.text) == written  # nothing but the verdict lines changed
    for number in range(1, len(ITEMS) + 1):
        assert done.text.count(_item_line(number, ANSWERS.get(number))) == 1
    judged = _verdicts(n1="right", n2="right", n3="right", n4="wrong")
    assert _view_verdicts(done) == judged
    assert _state_verdicts(folder) == judged
    assert (done.checkable, done.checking, done.check_error) == (0, False, None)
    assert api.notebook().last_error is None

    # One Notes call, on the Notes provider, for the two answers the code could not grade.
    assert _calls(wiremock) == [
        ("plan", MATERIAL_PROVIDER.chat_path, 200),
        ("exercises", MATERIAL_PROVIDER.chat_path, 200),
        ("check", notes_on.chat_path, 200),
    ]
    [seen] = _check_requests(wiremock)
    request = seen.json
    assert request["model"] == model
    assert request["stream"] is True
    if notes_on.protocol == "anthropic":
        # The Messages API needs a limit: the Notes budget, not the adapter's 1024 default.
        assert request["max_tokens"] == NOTES_MAX_TOKENS
        system: str = request["system"]
        turns = request["messages"]
    else:
        # Chat Completions leaves the output limit to the provider (`test_notebook_flow.py`).
        assert "max_tokens" not in request
        assert "max_completion_tokens" not in request
        [first, *turns] = request["messages"]
        assert first["role"] == "system"
        system = first["content"]
    assert system.startswith(
        f"You check an English learner's answers (CEFR level {LEARNER_LEVEL}) to "
        "fill-in-the-blank exercises."
    )
    assert (
        "with one short explanation in the learner's native language "
        f"(ISO 639 code `{LEARNER_L1}`)."
    ) in system
    assert "Reply with JSON only, no other text, in exactly this shape:" in system
    assert system.endswith(
        '{"verdicts": [{"item": "<item id>", "correct": true, "explanation": "<why, briefly>"}]}'
    )
    items = [
        f"{IDS[number - 1]} | {ITEMS[number - 1]['prompt']} | "
        f"{' / '.join(ITEMS[number - 1]['answers'])} | {answer}"
        for number, answer in (TAKE_CARE_OF, GIVED_UP)
    ]
    assert turns == [
        {
            "role": "user",
            "content": "Exercise items to check (id | prompt | accepted answers | "
            "learner's answer):\n" + "\n".join(items),
        }
    ]
    assert _keys_in_folder(folder) == []


FAILURES = [
    pytest.param("check-fails", 1, "The provider failed (HTTP 500): ", id="http-500"),
    pytest.param("check-not-json", 2, "The JSON is not valid: ", id="invalid-json"),
]


@pytest.mark.containers
@pytest.mark.parametrize(("stub", "calls", "reason"), FAILURES)
def test_failed_check_is_reported_and_leaves_the_file_alone(
    wiremock: WireMock, start_api: StartApi, stub: str, calls: int, reason: str
) -> None:
    """The Notes model fails: it answers 500, repeating the key it was sent, or answers with
    JSON that does not parse, twice (the answer and its one retry). The exact answers stay
    graded; no model verdict line is written; the file shows `check_error` and the note-taker
    `last_error`, both keyless. The next check, with the model fixed, clears the error and
    writes the verdicts."""
    MATERIAL_PROVIDER.answers(wiremock, "plan-exercises", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "exercises", MATERIAL_MODEL)
    NOTES_PROVIDER.answers(wiremock, stub, NOTES_MODEL)
    api = _start(start_api, wiremock, NOTES_PROVIDER)
    folder = _make_exercises(api, wiremock)

    written, accepted = _fill_and_check(api)

    def failed() -> LibraryFile | None:
        view = _done(api)
        return view if view is not None and view.check_error is not None else None

    view = _eventually(failed, "failed check", _diagnose(api, wiremock))
    assert view.text == accepted.text  # the exact answers' `✓` only, written before the call
    assert _verdict_lines(view.text) == {1: "✓", 2: "✓", 3: None, 4: None, 5: None}
    assert _without_verdicts(view.text) == written
    assert _view_verdicts(view) == _verdicts(n1="right", n2="right")
    assert _state_verdicts(folder) == _verdicts(n1="right", n2="right")
    assert (view.checkable, view.checking) == (2, False)  # still there to check
    check_error = view.check_error
    assert check_error is not None
    assert check_error.startswith(reason)
    last_error = api.notebook().last_error
    assert last_error is not None
    assert last_error.startswith(f"Answers in {EXERCISES_FILE} could not be checked: ")
    assert check_error.rstrip(". ") in last_error
    checks = _check_requests(wiremock)
    assert [(seen.path, seen.status) for seen in checks] == [
        (NOTES_PROVIDER.chat_path, 500 if stub == "check-fails" else 200)
    ] * calls
    if stub == "check-fails":
        assert "[API key]" in check_error  # the provider's words arrive, its key replaced
    else:
        assert "That answer could not be used: The JSON is not valid" in checks[1].body
    assert _keys_in({"check_error": check_error, "last_error": last_error}) == []
    assert _keys_in_folder(folder) == []

    # The model is fixed: pressing again judges the same two answers and clears the error.
    wiremock.reset()
    NOTES_PROVIDER.answers(wiremock, "check", NOTES_MODEL, delay_ms=CHECK_DELAY_MS)
    again = api.check()
    assert again.text == accepted.text  # nothing exact left to grade
    assert (again.checkable, again.checking) == (2, True)
    done = _eventually(lambda: _done(api), "check after the fix", _diagnose(api, wiremock))
    assert done.check_error is None
    assert _verdict_lines(done.text) == {
        1: "✓",
        2: "✓",
        3: "✓",
        4: f"✗ {ITEMS[3]['answers'][0]}: {WHY[IDS[3]]}",
        5: None,
    }
    assert _without_verdicts(done.text) == written
    assert _state_verdicts(folder) == _verdicts(n1="right", n2="right", n3="right", n4="wrong")
    assert done.checkable == 0
    assert [seen.status for seen in _check_requests(wiremock)] == [200]


@pytest.mark.containers
def test_learner_edit_during_a_check_is_kept(wiremock: WireMock, start_api: StartApi) -> None:
    """While the Notes model judges (a slow answer), the learner changes one judged answer,
    fills the last blank and adds a line. Their edit is saved and kept: the verdict lands only
    under the answer still there as it was judged, and the changed answer stays unjudged. Their
    editor's next save, based on the version before the verdicts, is refused instead of erasing
    them; a second check grades the two exact answers at once, without the model."""
    MATERIAL_PROVIDER.answers(wiremock, "plan-exercises", MATERIAL_MODEL)
    MATERIAL_PROVIDER.answers(wiremock, "exercises", MATERIAL_MODEL)
    NOTES_PROVIDER.answers(wiremock, "check", NOTES_MODEL, delay_ms=EDIT_DELAY_MS)
    api = _start(start_api, wiremock, NOTES_PROVIDER)
    folder = _make_exercises(api, wiremock)
    _, accepted = _fill_and_check(api)
    assert accepted.checking

    # The model has the answers (WireMock journals a request as it arrives, before its delayed
    # answer): the learner edits now, from the version the `202` gave.
    _eventually(
        lambda: _check_requests(wiremock) or None, "check request", _diagnose(api, wiremock)
    )
    edited = _replaced(accepted.text, _item_line(*GIVED_UP), _item_line(4, "gave up"))
    edited = _filled(edited, {5: "ran out"})
    edited += "\nMy own note: look after and take care of mean the same.\n"
    saved = api.write(edited, accepted.version)
    assert saved.text == edited
    assert saved.checking  # the model has not answered yet

    done = _eventually(lambda: _done(api), "finished check", _diagnose(api, wiremock))

    assert _verdict_lines(done.text) == {
        1: "✓",
        2: "✓",
        3: "✓",  # still the answer the model judged
        4: None,  # changed while it was judged: the `✗` for "gived up" is not written
        5: None,  # filled meanwhile, never asked about
    }
    assert _without_verdicts(done.text) == _without_verdicts(edited)  # the edit, whole
    assert _state_verdicts(folder) == _verdicts(n1="right", n2="right", n3="right")
    assert (done.checkable, done.checking, done.check_error) == (2, False, None)
    assert len(_check_requests(wiremock)) == 1

    # The learner's editor saves again over the version it had: refused, with the verdicts.
    stale = api.put(edited + "More notes.\n", saved.version)
    assert stale.status_code == httpx2.codes.CONFLICT, stale.text
    current = stale.json()["current"]
    assert current["text"] == done.text
    assert (folder / EXERCISES_FILE).read_text(encoding="utf-8") == done.text

    # The two answers left are exact now: graded at once, the model not asked.
    graded = api.check()
    assert _verdict_lines(graded.text) == {1: "✓", 2: "✓", 3: "✓", 4: "✓", 5: "✓"}
    assert _without_verdicts(graded.text) == _without_verdicts(edited)
    assert (graded.checkable, graded.checking, graded.check_error) == (0, False, None)
    assert _state_verdicts(folder) == _verdicts(
        n1="right", n2="right", n3="right", n4="right", n5="right"
    )
    assert len(_check_requests(wiremock)) == 1
