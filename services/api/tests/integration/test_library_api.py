"""`/v1/library` end to end (spec: "API", "The tree", "Security"; plan: Task 4's routes table and
Review Focus 3): the app as `build_container` wires it (one read cache, the folder browser, the
library service sharing the note-taker's `state.json` lock), handed to `create_app`, on a temp
folder that stands for `VT_NOTES_DIR`.

The note-taker runs as the api runs it. Its chat provider is a local port nothing listens on, so
a check it is handed fails at once and nothing leaves the machine.
"""

import asyncio
import json
import os
import socket
import time
from collections.abc import AsyncIterator, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import date, datetime, timedelta
from pathlib import Path, PurePosixPath
from typing import Any
from urllib.parse import quote

import httpx2
import pytest

from vt_api import openapi
from vt_api.config import Settings
from vt_api.container import build_container
from vt_api.domain.library.paths import PROTECTED_REASON
from vt_api.domain.notebook.exercises import ExerciseItem, ExerciseSet, append_set
from vt_api.domain.notebook.state import NotebookState, dump_state, parse_state
from vt_api.main import create_app
from vt_api.services.notebook_worker import NotebookWorker
from vt_contracts.library import (
    Dashboard,
    ExerciseStats,
    LibraryConflict,
    LibraryFile,
    LibraryTree,
    Protection,
    SearchResults,
)

TIMEOUT_S = 30.0
"""Long enough never to fire on a working note-taker; a broken one fails instead of hanging."""

STATE = ".tutor/state.json"
EXERCISES = "exercises/past-simple-irregular.md"
RENAME_KEEPS_FOLDER = "Rename keeps an entry in its folder."
PROTECTED = Protection(rename=PROTECTED_REASON, delete=PROTECTED_REASON)
FREE = Protection(rename=None, delete=None)

_NOT_AS_ROOT = pytest.mark.skipif(os.geteuid() == 0, reason="root ignores permissions")

PROSE = (
    "La guía de entrevistas: practicá el pasado simple. Ayer fui al cine y comí pochoclo. "
    "Yesterday I went to the cinema and ate popcorn.\n"
)
"""A line of a learner's note: accented, so folding has work to do."""
BIG_NOTES = 120
BIG_NOTE_CHARS = 8_000
"""A big library: 120 notes of 8 KB, about a million characters (the final review measured 1 s
for 365 notes). A search over it takes far longer than a tick of the event loop."""
HOLDING_EVERY = 20
"""As in a real library, few notes hold the word searched for: one in 20."""
TICK_S = 0.005
"""How often a coroutine beside the search asks to run."""
HELD_MAX_S = 0.1
"""How long that coroutine may wait past its turn while a search runs. It may wait longer on a
machine so busy that the search itself took over 4 times as long (see the test)."""


def _closed_port_url() -> str:
    """A local URL nothing listens on: a provider call there fails at once, and nothing leaves."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
    return f"http://127.0.0.1:{port}/v1"


def _settings(tmp_path: Path) -> Settings:
    """The production wiring, with the database, its key file and `VT_NOTES_DIR` (`notes/`) in
    `tmp_path`."""
    values: dict[str, Any] = {
        "database_url": f"sqlite:///{tmp_path}/voice-tutor.db",
        "secret_key_file": tmp_path / "secret.key",
        "keyring": False,
        "notes_dir": tmp_path / "notes",
        "llm_base_url": _closed_port_url(),
    }
    return Settings(_env_file=None, **values)


@dataclass(frozen=True, slots=True)
class LibraryApi:
    client: httpx2.AsyncClient
    folder: Path
    """`VT_NOTES_DIR`: the folder in use. Not created beforehand."""
    worker: NotebookWorker

    async def drain(self) -> None:
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()


@pytest.fixture
async def api(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[LibraryApi]:
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("HOME", str(home))  # never the developer's own
    settings = _settings(tmp_path)
    async with build_container(settings) as container:
        worker = container.notebook._worker
        assert isinstance(worker, NotebookWorker)
        app = create_app(settings, container=container)
        async with httpx2.AsyncClient(
            transport=httpx2.ASGITransport(app=app), base_url="http://test"
        ) as client:
            yield LibraryApi(client, tmp_path / "notes", worker)


# ---------------------------------------------------------------- helpers


def _put(folder: Path, path: str, text: str) -> Path:
    target = folder / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")
    return target


def _file(response: httpx2.Response, status: int = 200) -> LibraryFile:
    assert response.status_code == status, response.text
    return LibraryFile.model_validate_json(response.content)


def _problem(response: httpx2.Response, status: int) -> str:
    """The `detail` of a `{"detail": "..."}` answer."""
    assert response.status_code == status, response.text
    body = response.json()
    assert list(body) == ["detail"]
    detail = body["detail"]
    assert isinstance(detail, str)
    assert detail
    return detail


def _validation(response: httpx2.Response) -> None:
    """A malformed request: 422 with where and why, as a list."""
    assert response.status_code == 422, response.text
    issues = response.json()["detail"]
    assert isinstance(issues, list)
    assert issues


def _session(started: datetime, *, minutes: int, title: str) -> str:
    return (
        "---\n"
        "type: session\n"
        f"started: '{started.isoformat()}'\n"
        f"ended: '{(started + timedelta(minutes=minutes)).isoformat()}'\n"
        "level: B1\n"
        "notes: done\n"
        "notes_attempts: 0\n"
        f"title: {title}\n"
        "mistakes:\n"
        "- key: past-simple-irregular\n"
        "  label: Irregular past simple\n"
        "  examples: []\n"
        "---\n\n## Conversation\n\n**You:** Yesterday I goed to an interview.\n"
    )


def _exercises(folder: Path) -> Path:
    """The agent's exercise file and its records; item 1 answered exactly ("Went"), item 2
    answered wrong ("maked"), the rest blank."""
    exercises = ExerciseSet(
        title="Irregular past simple",
        items=[
            ExerciseItem(prompt="Yesterday I ____ to the cinema.", answers=["went"]),
            ExerciseItem(prompt="She ____ a cake last week.", answers=["made"]),
            ExerciseItem(prompt="We ____ the film twice.", answers=["saw"]),
            ExerciseItem(prompt="They ____ home late.", answers=["came"]),
            ExerciseItem(prompt="He ____ his keys.", answers=["lost"]),
        ],
    )
    text, records = append_set(
        None, key="past-simple-irregular", exercises=exercises, set_number=1, today=date.today()
    )
    text = text.replace("1. Yesterday I ____ to the cinema.", "1. Yesterday I Went to the cinema.")
    text = text.replace("2. She ____ a cake last week.", "2. She maked a cake last week.")
    _put(folder, STATE, dump_state(NotebookState(items=records)))
    return _put(folder, EXERCISES, text)


@contextmanager
def _mode(path: Path, mode: int) -> Iterator[None]:
    """`path` with `mode` for the block (tmp_path must still be removable afterwards)."""
    before = path.stat().st_mode
    path.chmod(mode)
    try:
        yield
    finally:
        path.chmod(before)


# ---------------------------------------------------------------- GET /v1/library/tree


async def test_get_tree(api: LibraryApi) -> None:
    _put(api.folder, "sessions/2026-12-01-1530.md", "# Session\n")
    _put(api.folder, "progress.md", "---\ntype: progress\n---\n")
    _put(api.folder, "notes/a.md", "# A\n")
    _put(api.folder, "notes/b.txt", "not a note")
    _put(api.folder, "data.json", "{}")
    _put(api.folder, STATE, dump_state(NotebookState()))
    _put(api.folder, ".trash/old.md", "# Old\n")

    response = await api.client.get("/v1/library/tree")

    assert response.status_code == 200, response.text
    tree = LibraryTree.model_validate_json(response.content)
    entries = {entry.path: (entry.kind, entry.protection) for entry in tree.entries}
    assert entries == {
        "sessions": ("folder", PROTECTED),
        "sessions/2026-12-01-1530.md": ("file", FREE),
        "progress.md": ("file", PROTECTED),
        "notes": ("folder", FREE),
        "notes/a.md": ("file", FREE),
    }


async def test_get_tree_of_a_folder_that_does_not_exist_yet(api: LibraryApi) -> None:
    response = await api.client.get("/v1/library/tree")

    assert response.status_code == 200, response.text
    assert response.json() == {"entries": []}


@_NOT_AS_ROOT
async def test_get_tree_of_a_folder_that_cannot_be_read_is_422(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# A\n")

    with _mode(api.folder, 0o000):
        response = await api.client.get("/v1/library/tree")

    _problem(response, 422)


# ---------------------------------------------------------------- GET /v1/library/file


async def test_get_file(api: LibraryApi) -> None:
    note = _put(api.folder, "notes/a.md", "---\ntitle: Ideas\ncreated: 2026-12-01\n---\nText.\n")

    view = _file(await api.client.get("/v1/library/file", params={"path": "notes/a.md"}))

    status = note.stat()
    assert view.path == "notes/a.md"
    assert view.text == note.read_text(encoding="utf-8")
    assert view.version == f"{status.st_mtime_ns}-{status.st_size}"
    assert (view.title, view.kind) == ("Ideas", "note")
    assert view.properties == {"title": "Ideas", "created": "2026-12-01"}
    assert view.protection == FREE


async def test_get_file_that_does_not_exist_is_404(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# A\n")

    response = await api.client.get("/v1/library/file", params={"path": "notes/missing.md"})

    _problem(response, 404)


# ---------------------------------------------------------------- PUT /v1/library/file


async def test_put_file_creates_then_replaces_with_the_version_read(api: LibraryApi) -> None:
    created = _file(
        await api.client.put(
            "/v1/library/file", json={"path": "notes/new.md", "text": "# New\n", "version": None}
        )
    )
    replaced = _file(
        await api.client.put(
            "/v1/library/file",
            json={"path": "notes/new.md", "text": "# New\n\nMore.\n", "version": created.version},
        )
    )

    note = api.folder / "notes/new.md"
    assert note.read_text(encoding="utf-8") == "# New\n\nMore.\n"
    assert (created.title, replaced.text) == ("New", "# New\n\nMore.\n")
    assert replaced.version != created.version
    assert _file(await api.client.get("/v1/library/file", params={"path": "notes/new.md"})) == (
        replaced
    )


async def test_put_file_over_a_newer_version_is_409_with_the_current_file(
    api: LibraryApi,
) -> None:
    note = _put(api.folder, "notes/a.md", "# A\n")
    read = _file(await api.client.get("/v1/library/file", params={"path": "notes/a.md"}))
    note.write_text("# A\n\nThe note-taker wrote here meanwhile.\n", encoding="utf-8")

    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/a.md", "text": "# Mine\n", "version": read.version}
    )

    assert response.status_code == 409, response.text
    conflict = LibraryConflict.model_validate_json(response.content)
    assert conflict.current is not None
    assert conflict.current.text == "# A\n\nThe note-taker wrote here meanwhile.\n"
    assert note.read_text(encoding="utf-8") == "# A\n\nThe note-taker wrote here meanwhile.\n"


async def test_put_file_creating_one_that_exists_is_409(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# Already here\n")

    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/a.md", "text": "# New\n", "version": None}
    )

    assert response.status_code == 409, response.text
    current = LibraryConflict.model_validate_json(response.content).current
    assert current is not None
    assert current.text == "# Already here\n"


async def test_put_file_that_was_deleted_is_409_without_a_current_file(api: LibraryApi) -> None:
    note = _put(api.folder, "notes/a.md", "# A\n")
    read = _file(await api.client.get("/v1/library/file", params={"path": "notes/a.md"}))
    note.unlink()

    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/a.md", "text": "# Mine\n", "version": read.version}
    )

    assert response.status_code == 409, response.text
    assert response.json() == {"current": None}
    assert not note.exists()


@pytest.mark.parametrize(
    "body",
    [
        {"path": "notes/a.md", "text": "x" * 1_000_001, "version": None},
        {"path": "notes/a.md", "text": "x", "version": None, "extra": True},
        {"path": "", "text": "x", "version": None},
        {"path": "notes/a.md", "text": "x"},
    ],
    ids=["text-too-long", "extra-field", "empty-path", "no-version"],
)
async def test_put_file_malformed_body_is_a_validation_problem(
    api: LibraryApi, body: dict[str, object]
) -> None:
    response = await api.client.put("/v1/library/file", json=body)

    _validation(response)
    assert "x" * 100 not in response.text  # the body is never echoed back
    assert not (api.folder / "notes/a.md").exists()


async def test_put_file_that_is_not_a_note_is_422(api: LibraryApi) -> None:
    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/a.txt", "text": "x", "version": None}
    )

    _problem(response, 422)
    assert not (api.folder / "notes/a.txt").exists()


@_NOT_AS_ROOT
async def test_put_file_into_a_folder_that_cannot_be_written_is_422(api: LibraryApi) -> None:
    (api.folder / "notes").mkdir(parents=True)

    with _mode(api.folder / "notes", 0o555):
        response = await api.client.put(
            "/v1/library/file", json={"path": "notes/a.md", "text": "# A\n", "version": None}
        )

    _problem(response, 422)


# ---------------------------------------------------------------- POST /v1/library/folders


async def test_post_folders(api: LibraryApi) -> None:
    created = await api.client.post("/v1/library/folders", json={"path": "notes/Mis guías"})
    again = await api.client.post("/v1/library/folders", json={"path": "notes/Mis guías"})
    hidden = await api.client.post("/v1/library/folders", json={"path": "notes/.git"})
    extra = await api.client.post("/v1/library/folders", json={"path": "x", "parents": True})

    assert created.status_code == 201, created.text
    assert (api.folder / "notes/Mis guías").is_dir()
    _problem(again, 409)
    _problem(hidden, 422)
    assert not (api.folder / "notes/.git").exists()
    _validation(extra)


# ---------------------------------------------------------------- POST /v1/library/move


async def test_post_move(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# A\n")

    response = await api.client.post(
        "/v1/library/move", json={"source": "notes/a.md", "target": "notes/b.md"}
    )

    assert response.status_code == 200, response.text
    assert response.json() == {"path": "notes/b.md"}
    assert (api.folder / "notes/b.md").read_text(encoding="utf-8") == "# A\n"
    assert not (api.folder / "notes/a.md").exists()


async def test_post_move_status_codes(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# A\n")
    _put(api.folder, "notes/b.md", "# B\n")
    _put(api.folder, "progress.md", "---\ntype: progress\n---\n")
    (api.folder / "other").mkdir()

    async def move(source: str, target: str) -> httpx2.Response:
        return await api.client.post("/v1/library/move", json={"source": source, "target": target})

    _problem(await move("notes/missing.md", "notes/c.md"), 404)
    _problem(await move("notes/a.md", "notes/b.md"), 409)
    assert _problem(await move("progress.md", "goals.md"), 409) == PROTECTED_REASON
    assert _problem(await move("notes/a.md", "other/a.md"), 422) == RENAME_KEEPS_FOLDER
    _validation(
        await api.client.post("/v1/library/move", json={"from": "notes/a.md", "to": "notes/c.md"})
    )
    assert (api.folder / "notes/a.md").read_text(encoding="utf-8") == "# A\n"
    assert (api.folder / "notes/b.md").read_text(encoding="utf-8") == "# B\n"
    assert (api.folder / "progress.md").exists()


# ---------------------------------------------------------------- DELETE /v1/library/entries


async def test_delete_entries(api: LibraryApi) -> None:
    _put(api.folder, "notes/a.md", "# A\n")
    _put(api.folder, "progress.md", "---\ntype: progress\n---\n")
    (api.folder / "sessions").mkdir()

    trashed = await api.client.delete("/v1/library/entries", params={"path": "notes/a.md"})
    missing = await api.client.delete("/v1/library/entries", params={"path": "notes/a.md"})
    progress = await api.client.delete("/v1/library/entries", params={"path": "progress.md"})
    sessions = await api.client.delete("/v1/library/entries", params={"path": "sessions"})

    assert trashed.status_code == 200, trashed.text
    assert trashed.json() == {"trashed_to": ".trash/notes/a.md"}
    assert (api.folder / ".trash/notes/a.md").read_text(encoding="utf-8") == "# A\n"
    _problem(missing, 404)
    assert _problem(progress, 409) == PROTECTED_REASON
    assert _problem(sessions, 409) == PROTECTED_REASON
    assert (api.folder / "progress.md").exists()
    assert (api.folder / "sessions").is_dir()


# ---------------------------------------------------------------- GET /v1/library/search


async def test_get_search(api: LibraryApi) -> None:
    _put(api.folder, "notes/phrasal.md", "---\ntitle: Phrasal verbs\n---\nGet up early.\n")
    _put(api.folder, "notes/get.md", "# Get together\n")
    _put(api.folder, STATE, dump_state(NotebookState(agent_focus="get it")))

    response = await api.client.get("/v1/library/search", params={"q": "get"})
    short = await api.client.get("/v1/library/search", params={"q": "g"})

    assert response.status_code == 200, response.text
    results = SearchResults.model_validate_json(response.content).results
    assert [(result.path, result.title, result.name_match) for result in results] == [
        ("notes/get.md", "Get together", True),
        ("notes/phrasal.md", "Phrasal verbs", False),
    ]
    assert [snippet.match for snippet in results[1].snippets] == ["Get"]
    assert short.status_code == 200, short.text
    assert short.json() == {"results": []}


def _big_library(folder: Path, *, word: str) -> list[str]:
    """`BIG_NOTES` notes of `BIG_NOTE_CHARS` of prose; one in `HOLDING_EVERY` ends with `word`.
    The paths of those, in order."""
    body = PROSE * (BIG_NOTE_CHARS // len(PROSE))
    holding: list[str] = []
    for number in range(BIG_NOTES):
        path = f"guides/long-{number:03}.md"
        ending = f"Palabra: {word}.\n" if number % HOLDING_EVERY == 0 else ""
        _put(folder, path, f"# Long guide {number}\n\n{body}{ending}")
        if ending:
            holding.append(path)
    return holding


async def _longest_wait(stop: asyncio.Event) -> float:
    """Until `stop` is set, a coroutine on the event loop asks to run every `TICK_S`: the longest
    it waited past its turn, which is how long the loop was held by something else."""
    longest = 0.0
    last = time.perf_counter()
    while not stop.is_set():
        await asyncio.sleep(TICK_S)
        now = time.perf_counter()
        longest = max(longest, now - last - TICK_S)
        last = now
    return longest


async def test_a_search_leaves_the_api_free_to_answer(api: LibraryApi) -> None:
    """Final review: search folded every note in pure Python on the api's event loop, so while
    it ran nothing else did: every other request, a conversation's WebSocket included, waited
    for it (1 s for 365 notes). Over a big library, a coroutine beside the search is never held
    for `HELD_MAX_S`, while the search itself takes several times that. On a machine busy enough
    to slow everything down, it may wait up to a quarter of the search's own time: a search
    holding the loop holds it for nearly all of it.

    The api's first request pays one-off costs on the loop (tens of ms, before the search
    begins), so a search over the still empty folder comes first."""
    warm = await api.client.get("/v1/library/search", params={"q": "zanahoria"})
    assert warm.json() == {"results": []}
    holding = _big_library(api.folder, word="zanahoria")
    stop = asyncio.Event()
    beside = asyncio.create_task(_longest_wait(stop))
    await asyncio.sleep(TICK_S)  # running before the search starts

    began = time.perf_counter()
    response = await api.client.get("/v1/library/search", params={"q": "Zanahoria"})
    took = time.perf_counter() - began
    stop.set()
    held = await beside

    assert response.status_code == 200, response.text
    results = SearchResults.model_validate_json(response.content).results
    assert sorted(result.path for result in results) == holding
    assert {snippet.match for result in results for snippet in result.snippets} == {"zanahoria"}
    assert held < max(HELD_MAX_S, took / 4), (
        f"a search of {took:.2f} s held the api's event loop for {held:.2f} s"
    )


# ---------------------------------------------------------------- GET /v1/library/dashboard


async def test_get_dashboard_of_a_folder_that_does_not_exist_yet(api: LibraryApi) -> None:
    response = await api.client.get("/v1/library/dashboard")

    assert response.status_code == 200, response.text
    assert Dashboard.model_validate_json(response.content) == Dashboard(
        streak_days=0,
        practised_today=False,
        week_sessions=0,
        week_minutes=0,
        exercises=ExerciseStats(judged=0, right=0, to_do=0),
        goals=[],
        goals_error=None,
        mistakes=[],
        recent=[],
    )


async def test_get_dashboard(api: LibraryApi) -> None:
    started = datetime.now().astimezone().replace(hour=0, minute=1, second=0, microsecond=0)
    _put(api.folder, "sessions/today.md", _session(started, minutes=20, title="At the bakery"))
    _put(api.folder, "progress.md", "---\ngoals: [unclosed\n---\n")

    response = await api.client.get("/v1/library/dashboard")

    assert response.status_code == 200, response.text
    dashboard = Dashboard.model_validate_json(response.content)
    assert (dashboard.streak_days, dashboard.practised_today) == (1, True)
    assert (dashboard.week_sessions, dashboard.week_minutes) == (1, 20)
    assert dashboard.goals == []
    assert dashboard.goals_error is not None
    assert [(mistake.key, mistake.sessions) for mistake in dashboard.mistakes] == [
        ("past-simple-irregular", 1)
    ]
    assert [(note.path, note.kind, note.title) for note in dashboard.recent] == [
        ("sessions/today.md", "session", "At the bakery")
    ]


# ---------------------------------------------------------------- POST /v1/library/check


async def test_post_check(api: LibraryApi) -> None:
    """Exact answers are graded at once (202 with the file as it is now); the rest go to the
    note-taker, whose provider is unreachable here: the check fails, and the file says so."""
    note = _exercises(api.folder)

    view = _file(await api.client.post("/v1/library/check", json={"path": EXERCISES}), 202)

    assert "1. Yesterday I Went to the cinema.\n   ✓\n" in note.read_text(encoding="utf-8")
    assert view.text == note.read_text(encoding="utf-8")
    assert [item.verdict for item in view.items] == ["right", None, None, None, None]
    state = parse_state((api.folder / STATE).read_text(encoding="utf-8"))
    assert [item.verdict for item in state.items] == ["right", None, None, None, None]

    await api.drain()

    after = _file(await api.client.get("/v1/library/file", params={"path": EXERCISES}))
    assert after.checking is False
    assert after.check_error is not None
    assert after.checkable == 1
    assert "✗" not in after.text


async def test_post_check_status_codes(api: LibraryApi) -> None:
    _put(api.folder, STATE, dump_state(NotebookState()))

    missing = await api.client.post("/v1/library/check", json={"path": EXERCISES})
    extra = await api.client.post("/v1/library/check", json={"path": EXERCISES, "all": True})

    _problem(missing, 404)
    _validation(extra)


# ---------------------------------------------------------------- Review Focus 3

ODD_FOLDER = "Mis guías #1 100%?"
ODD_NAME = "Guía #2 100%?.md"
ODD_RENAMED = "Guía #3 ¿100%?.md"


async def test_names_with_spaces_accents_hash_percent_and_question_marks(api: LibraryApi) -> None:
    """Created, read, found, renamed and deleted through the routes, with the path in the body or
    URL-encoded in the query string."""
    path = f"{ODD_FOLDER}/{ODD_NAME}"
    renamed = f"{ODD_FOLDER}/{ODD_RENAMED}"

    made = await api.client.post("/v1/library/folders", json={"path": ODD_FOLDER})
    written = _file(
        await api.client.put(
            "/v1/library/file", json={"path": path, "text": "# Guía\n", "version": None}
        )
    )
    by_params = _file(await api.client.get("/v1/library/file", params={"path": path}))
    by_url = _file(await api.client.get(f"/v1/library/file?path={quote(path, safe='')}"))
    tree = LibraryTree.model_validate_json((await api.client.get("/v1/library/tree")).content)
    found = SearchResults.model_validate_json(
        (await api.client.get(f"/v1/library/search?q={quote('guia #2 100%?', safe='')}")).content
    )

    assert made.status_code == 201, made.text
    assert (api.folder / ODD_FOLDER / ODD_NAME).read_text(encoding="utf-8") == "# Guía\n"
    assert written.path == path
    assert by_params == by_url
    assert (by_params.path, by_params.text, by_params.version) == (
        path,
        "# Guía\n",
        written.version,
    )
    assert {ODD_FOLDER, path} <= {entry.path for entry in tree.entries}
    assert [(result.path, result.name_match) for result in found.results] == [(path, True)]

    moved = await api.client.post("/v1/library/move", json={"source": path, "target": renamed})
    gone = await api.client.get(f"/v1/library/file?path={quote(path, safe='')}")
    read_renamed = _file(await api.client.get(f"/v1/library/file?path={quote(renamed, safe='')}"))

    assert moved.status_code == 200, moved.text
    assert moved.json() == {"path": renamed}
    _problem(gone, 404)
    assert read_renamed.text == "# Guía\n"

    trashed = await api.client.delete(f"/v1/library/entries?path={quote(renamed, safe='')}")
    trashed_folder = await api.client.delete("/v1/library/entries", params={"path": ODD_FOLDER})

    assert trashed.status_code == 200, trashed.text
    assert trashed.json() == {"trashed_to": f".trash/{renamed}"}
    # `.trash/<folder>` now holds the trashed note: the folder goes beside it, numbered.
    assert trashed_folder.json() == {"trashed_to": f".trash/{ODD_FOLDER} 2"}
    assert (api.folder / ".trash" / ODD_FOLDER / ODD_RENAMED).read_text(encoding="utf-8") == (
        "# Guía\n"
    )
    assert (api.folder / ".trash" / f"{ODD_FOLDER} 2").is_dir()
    assert not (api.folder / ODD_FOLDER).exists()


# ---------------------------------------------------------------- nothing outside the folder


@pytest.mark.parametrize(
    ("method", "url", "body"),
    [
        ("GET", "/v1/library/file?path=.tutor/state.json", None),
        ("GET", f"/v1/library/file?path={quote('.tutor/state.json', safe='')}", None),
        ("GET", "/v1/library/file?path=.trash/notes/a.md", None),
        ("GET", "/v1/library/file?path=notes/.hidden.md", None),
        ("GET", f"/v1/library/file?path={quote('../secret.md', safe='')}", None),
        ("GET", f"/v1/library/file?path={quote('notes/../../secret.md', safe='')}", None),
        ("GET", f"/v1/library/file?path={quote('/etc/passwd', safe='')}", None),
        ("PUT", "/v1/library/file", {"path": ".tutor/state.md", "text": "{}", "version": None}),
        ("PUT", "/v1/library/file", {"path": "../secret.md", "text": "mine", "version": None}),
        ("POST", "/v1/library/folders", {"path": ".tutor/x"}),
        ("POST", "/v1/library/move", {"source": STATE, "target": ".tutor/other.json"}),
        ("POST", "/v1/library/move", {"source": "notes/a.md", "target": "notes/.a.md"}),
        ("DELETE", "/v1/library/entries?path=.tutor", None),
        ("DELETE", "/v1/library/entries?path=.trash", None),
        ("DELETE", f"/v1/library/entries?path={quote('../secret.md', safe='')}", None),
        ("POST", "/v1/library/check", {"path": STATE}),
    ],
)
async def test_dot_paths_are_unreachable(
    api: LibraryApi, tmp_path: Path, method: str, url: str, body: dict[str, object] | None
) -> None:
    """`.tutor/state.json`, the trash, any dot-entry and anything outside the folder answer 422
    with a reason, and nothing is read, written, moved or created there."""
    state = _put(api.folder, STATE, dump_state(NotebookState(agent_focus="private")))
    _put(api.folder, ".trash/notes/a.md", "# Trashed\n")
    _put(api.folder, "notes/a.md", "# A\n")
    _put(api.folder, "notes/.hidden.md", "# Hidden\n")
    secret = _put(tmp_path, "secret.md", "# Secret\n")
    before = state.read_text(encoding="utf-8")

    response = await api.client.request(method, url, json=body)

    _problem(response, 422)
    assert "private" not in response.text
    assert "Secret" not in response.text
    assert state.read_text(encoding="utf-8") == before
    assert sorted(child.name for child in (api.folder / ".tutor").iterdir()) == ["state.json"]
    assert secret.read_text(encoding="utf-8") == "# Secret\n"
    assert (api.folder / ".trash/notes/a.md").exists()
    assert (api.folder / "notes/a.md").exists()


async def test_links_leading_out_are_unreachable(api: LibraryApi, tmp_path: Path) -> None:
    secret = _put(tmp_path, "outside/secret.md", "# Secret\n")
    (api.folder / "notes").mkdir(parents=True)
    (api.folder / "notes/link.md").symlink_to(secret)
    (api.folder / "linked").symlink_to(secret.parent, target_is_directory=True)

    read = await api.client.get("/v1/library/file", params={"path": "notes/link.md"})
    write = await api.client.put(
        "/v1/library/file", json={"path": "notes/link.md", "text": "mine", "version": None}
    )
    write_through = await api.client.put(
        "/v1/library/file", json={"path": "linked/new.md", "text": "mine", "version": None}
    )
    tree = LibraryTree.model_validate_json((await api.client.get("/v1/library/tree")).content)
    found = await api.client.get("/v1/library/search", params={"q": "secret"})

    _problem(read, 422)
    assert "# Secret" not in read.text
    _problem(write, 422)
    _problem(write_through, 422)
    assert "# Secret" not in write.text
    assert secret.read_text(encoding="utf-8") == "# Secret\n"
    assert not (secret.parent / "new.md").exists()
    assert {entry.path for entry in tree.entries} == {"notes"}
    assert found.json() == {"results": []}


# ---------------------------------------------------------------- OpenAPI


def test_openapi_lists_library_routes() -> None:
    paths = json.loads(openapi.schema_json())["paths"]
    operations = {
        (path, method)
        for path, item in paths.items()
        if path.startswith("/v1/library")
        for method in item
    }

    assert operations == {
        ("/v1/library/tree", "get"),
        ("/v1/library/file", "get"),
        ("/v1/library/file", "put"),
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/search", "get"),
        ("/v1/library/dashboard", "get"),
        ("/v1/library/check", "post"),
    }
    assert all(paths[path][method]["tags"] == ["library"] for path, method in operations)

    def responses(path: str, method: str) -> dict[str, Any]:
        found: dict[str, Any] = paths[path][method]["responses"]
        return found

    def refs(path: str, method: str, status: str) -> set[str]:
        schema = responses(path, method)[status]["content"]["application/json"]["schema"]
        return {option["$ref"] for option in schema.get("anyOf", [schema])}

    def schema(name: str) -> str:
        return f"#/components/schemas/{name}"

    problem = schema("ProblemDetail")
    assert refs("/v1/library/tree", "get", "200") == {schema("LibraryTree")}
    assert refs("/v1/library/file", "get", "200") == {schema("LibraryFile")}
    assert refs("/v1/library/file", "put", "200") == {schema("LibraryFile")}
    assert refs("/v1/library/move", "post", "200") == {schema("MoveResult")}
    assert refs("/v1/library/entries", "delete", "200") == {schema("TrashResult")}
    assert refs("/v1/library/search", "get", "200") == {schema("SearchResults")}
    assert refs("/v1/library/dashboard", "get", "200") == {schema("Dashboard")}
    assert refs("/v1/library/check", "post", "202") == {schema("LibraryFile")}
    assert "200" not in responses("/v1/library/check", "post")
    assert "201" in responses("/v1/library/folders", "post")
    assert "200" not in responses("/v1/library/folders", "post")
    # The editor's conflict carries the file as it is now, typed for the UI.
    assert refs("/v1/library/file", "put", "409") == {schema("LibraryConflict")}
    for path, method in [
        ("/v1/library/file", "get"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/check", "post"),
    ]:
        assert refs(path, method, "404") == {problem}, (path, method)
    for path, method in [
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
    ]:
        assert refs(path, method, "409") == {problem}, (path, method)
    for path, method in [
        ("/v1/library/file", "get"),
        ("/v1/library/file", "put"),
        ("/v1/library/folders", "post"),
        ("/v1/library/move", "post"),
        ("/v1/library/entries", "delete"),
        ("/v1/library/check", "post"),
    ]:
        assert problem in refs(path, method, "422"), (path, method)
    request_bodies = {
        (path, method): paths[path][method]["requestBody"]["content"]["application/json"]["schema"][
            "$ref"
        ]
        for path, method in [
            ("/v1/library/file", "put"),
            ("/v1/library/folders", "post"),
            ("/v1/library/move", "post"),
            ("/v1/library/check", "post"),
        ]
    }
    assert request_bodies == {
        ("/v1/library/file", "put"): schema("FileWrite"),
        ("/v1/library/folders", "post"): schema("NewFolder"),
        ("/v1/library/move", "post"): schema("MoveRequest"),
        ("/v1/library/check", "post"): schema("CheckRequest"),
    }


# ---------------------------------------------------------------- audit: links leading out


@pytest.fixture
def outside(tmp_path: Path) -> Path:
    """A folder beside the learning folder, with a note and a session note in it: what a link
    planted in the learning folder (a sync tool, a hand) could lead to."""
    _put(tmp_path, "outside/secret.md", "# Secret\n")
    started = datetime.now().astimezone().replace(hour=0, minute=1, second=0, microsecond=0)
    _put(tmp_path, "outside/session.md", _session(started, minutes=20, title="Not mine"))
    return tmp_path / "outside"


def _snapshot(folder: Path) -> dict[str, str]:
    return {
        str(path.relative_to(folder)): path.read_text(encoding="utf-8")
        for path in sorted(folder.rglob("*"))
        if path.is_file()
    }


async def test_a_move_onto_a_link_leading_out_is_422(api: LibraryApi, outside: Path) -> None:
    _put(api.folder, "notes/a.md", "# A\n")
    (api.folder / "notes/link.md").symlink_to(outside / "secret.md")
    before = _snapshot(outside)

    response = await api.client.post(
        "/v1/library/move", json={"source": "notes/a.md", "target": "notes/link.md"}
    )

    _problem(response, 422)
    assert "# Secret" not in response.text
    assert _snapshot(outside) == before
    assert (api.folder / "notes/a.md").read_text(encoding="utf-8") == "# A\n"
    assert (api.folder / "notes/link.md").is_symlink()


@pytest.mark.parametrize("method", ["move", "delete"])
@pytest.mark.parametrize("link", ["notes/link.md", "linked"], ids=["file", "folder"])
async def test_a_link_leading_out_is_never_renamed_or_trashed(
    api: LibraryApi, outside: Path, method: str, link: str
) -> None:
    """The library does not see such a link (the tree leaves it out), so it cannot rename or
    trash it either: refused, and nothing outside is touched."""
    (api.folder / "notes").mkdir(parents=True)
    (api.folder / "notes/link.md").symlink_to(outside / "secret.md")
    (api.folder / "linked").symlink_to(outside, target_is_directory=True)
    before = _snapshot(outside)

    if method == "move":
        target = str(PurePosixPath(link).with_name("renamed" + PurePosixPath(link).suffix))
        response = await api.client.post(
            "/v1/library/move", json={"source": link, "target": target}
        )
    else:
        response = await api.client.delete("/v1/library/entries", params={"path": link})

    assert response.status_code in {404, 422}, response.text
    assert "# Secret" not in response.text
    assert _snapshot(outside) == before
    assert (api.folder / link).is_symlink()
    assert not (api.folder / ".trash").exists()


async def test_trashing_through_a_trash_folder_leading_out_is_422(
    api: LibraryApi, outside: Path
) -> None:
    """A `.trash` that is a link out of the folder would carry the learner's note away: the
    delete is refused and the note stays where it is."""
    _put(api.folder, "notes/a.md", "# A\n")
    (api.folder / ".trash").symlink_to(outside, target_is_directory=True)
    before = _snapshot(outside)

    response = await api.client.delete("/v1/library/entries", params={"path": "notes/a.md"})

    _problem(response, 422)
    assert (api.folder / "notes/a.md").read_text(encoding="utf-8") == "# A\n"
    assert _snapshot(outside) == before


async def test_a_new_folder_through_a_link_leading_out_is_422(
    api: LibraryApi, outside: Path
) -> None:
    api.folder.mkdir()
    (api.folder / "linked").symlink_to(outside, target_is_directory=True)

    response = await api.client.post("/v1/library/folders", json={"path": "linked/new"})

    _problem(response, 422)
    assert not (outside / "new").exists()


async def test_checking_a_link_leading_out_is_422(api: LibraryApi, outside: Path) -> None:
    (api.folder / "exercises").mkdir(parents=True)
    _put(outside, "past.md", "1. Yesterday I Went to the cinema.\n")
    (api.folder / EXERCISES).symlink_to(outside / "past.md")
    before = _snapshot(outside)

    response = await api.client.post("/v1/library/check", json={"path": EXERCISES})

    _problem(response, 422)
    assert "cinema" not in response.text
    assert _snapshot(outside) == before


async def test_the_panel_never_counts_or_shows_notes_behind_a_link_out(
    api: LibraryApi, outside: Path
) -> None:
    (api.folder / "sessions").mkdir(parents=True)
    (api.folder / "notes").mkdir()
    (api.folder / "sessions/linked.md").symlink_to(outside / "session.md")
    (api.folder / "notes/link.md").symlink_to(outside / "secret.md")
    (api.folder / "elsewhere").symlink_to(outside, target_is_directory=True)

    response = await api.client.get("/v1/library/dashboard")

    assert response.status_code == 200, response.text
    dashboard = Dashboard.model_validate_json(response.content)
    assert (dashboard.streak_days, dashboard.week_sessions, dashboard.mistakes) == (0, 0, [])
    assert dashboard.recent == []
    assert "Not mine" not in response.text


# ---------------------------------------------------------------- audit: versions


@pytest.mark.parametrize("version", ["", "garbage", "12", "1-2-3", "x-y"])
async def test_put_file_with_a_version_no_file_can_have_is_409_with_the_current_file(
    api: LibraryApi, version: str
) -> None:
    note = _put(api.folder, "notes/a.md", "# A\n")
    absent = {"path": "notes/new.md", "text": "# New\n", "version": version}

    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/a.md", "text": "# Mine\n", "version": version}
    )
    missing = await api.client.put("/v1/library/file", json=absent)

    assert response.status_code == 409, response.text
    current = LibraryConflict.model_validate_json(response.content).current
    assert current is not None
    assert current.text == "# A\n"
    assert note.read_text(encoding="utf-8") == "# A\n"
    assert missing.status_code == 409, missing.text
    assert missing.json() == {"current": None}
    assert not (api.folder / "notes/new.md").exists()


# ---------------------------------------------------------------- audit: an unreadable folder


@_NOT_AS_ROOT
@pytest.mark.parametrize(
    ("method", "url", "body"),
    [
        ("GET", "/v1/library/search?q=note", None),
        ("GET", "/v1/library/dashboard", None),
        ("GET", "/v1/library/file?path=notes/a.md", None),
        ("PUT", "/v1/library/file", {"path": "notes/a.md", "text": "# Mine\n", "version": None}),
        ("POST", "/v1/library/folders", {"path": "notes/new"}),
        ("POST", "/v1/library/move", {"source": "notes/a.md", "target": "notes/b.md"}),
        ("DELETE", "/v1/library/entries?path=notes/a.md", None),
        ("POST", "/v1/library/check", {"path": EXERCISES}),
    ],
)
async def test_every_route_on_a_folder_that_cannot_be_read_is_422(
    api: LibraryApi, method: str, url: str, body: dict[str, object] | None
) -> None:
    """The panel, search and every operation answer 422 with the reason (as the tree does),
    and nothing changes."""
    _put(api.folder, "notes/a.md", "# A note\n")
    _exercises(api.folder)
    before = _snapshot(api.folder)

    with _mode(api.folder, 0o000):
        response = await api.client.request(method, url, json=body)

    _problem(response, 422)
    assert _snapshot(api.folder) == before


# ---------------------------------------------------------------- audit: odd front matter


async def test_get_file_with_nan_and_infinity_in_its_front_matter_is_strict_json(
    api: LibraryApi,
) -> None:
    _put(api.folder, "notes/odd.md", "---\nscore: .nan\nlimit: .inf\nfloor: -.inf\n---\nText.\n")

    response = await api.client.get("/v1/library/file", params={"path": "notes/odd.md"})

    assert response.status_code == 200, response.text

    def refuse(constant: str) -> object:
        raise AssertionError(f"{constant} is not JSON")

    body = json.loads(response.text, parse_constant=refuse)
    assert set(body["properties"]) == {"score", "limit", "floor"}


async def test_put_file_conflict_on_a_note_with_nan_in_its_front_matter_is_409(
    api: LibraryApi,
) -> None:
    """The 409 carries the note as it is now, properties included, as strict JSON."""
    text = "---\nscore: .nan\nlimit: .inf\n---\nText.\n"
    _put(api.folder, "notes/odd.md", text)

    response = await api.client.put(
        "/v1/library/file", json={"path": "notes/odd.md", "text": "# Mine\n", "version": "0-0"}
    )

    assert response.status_code == 409, response.text
    current = LibraryConflict.model_validate_json(response.content).current
    assert current is not None
    assert current.text == text
