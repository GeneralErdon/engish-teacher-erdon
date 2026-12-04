"""`/v1/notebook` end to end (spec: "Settings and API", "Material requests and triggers"): the
real service, note-taker, folder adapter and SQL store, on a temp folder that stands for
`VT_NOTES_DIR`. The chat provider is faked at the HTTP transport (`httpx2.MockTransport`).

The note-taker runs as the api runs it (`NotebookService.start()`), wired as `build_container`
wires it: one provider gate and one `state.json` lock shared by the service and the worker, and
Automatic material read from the service. `drain()` waits until it has nothing left to do."""

import asyncio
import itertools
import os
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager, contextmanager
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from unittest.mock import create_autospec

import httpx2
import pytest
from pydantic import SecretStr

from vt_api.adapters.chat_factory import SdkChatModelFactory
from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.adapters.sql.database import Database
from vt_api.adapters.sql.llm_config import SqlLlmConfigRepository
from vt_api.adapters.sql.notebook_settings import SqlNotebookSettingsRepository
from vt_api.config import Settings
from vt_api.container import Container, build_container
from vt_api.domain.llm import environment_config
from vt_api.domain.notebook.state import FailedRequest, NotebookState, dump_state
from vt_api.main import create_app
from vt_api.services.folder_cache import FolderCache
from vt_api.services.learner import LearnerService
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.notebook_worker import MAX_REQUEST_ATTEMPTS, NotebookWorker
from vt_api.services.provider_gate import ProviderGate
from vt_api.services.speech import SpeechService
from vt_contracts.library import FolderListing
from vt_contracts.notebook import NotebookView

TIMEOUT_S = 10.0
"""Long enough never to fire on a working note-taker; a broken one fails instead of hanging."""

RELATIVE = "The folder must be an absolute path."
REQUEST = "phrasal verbs exercises"


class Overloaded:
    """The environment's chat provider (`http://llm/v1`, model "m"), overloaded: every call
    answers 503. Counts the calls."""

    def __init__(self) -> None:
        self.calls = 0

    def __call__(self, request: httpx2.Request) -> httpx2.Response:
        self.calls += 1
        error = {"message": "The server is overloaded.", "type": "server_error"}
        return httpx2.Response(503, json={"error": error})


def _notebook(
    database: Database, llm: LlmService, learner: LearnerService, notes_dir: Path
) -> tuple[NotebookService, NotebookWorker]:
    """As `build_container` wires them: the worker built first, with a closure over the service
    for Automatic material; one gate, one `state.json` lock and one read cache for both."""
    gate = ProviderGate()
    state_lock = asyncio.Lock()
    cache = FolderCache()
    ids = itertools.count(1)

    async def auto_material() -> bool:
        return await notebook.auto_material()

    worker = NotebookWorker(
        llm=llm,
        learner=learner,
        folders=LocalFolderStore,
        gate=gate,
        auto_material=auto_material,
        now=lambda: datetime.now().astimezone(),
        new_id=lambda: f"w{next(ids)}",
        state_lock=state_lock,
        cache=cache,
    )
    notebook = NotebookService(
        repository=SqlNotebookSettingsRepository(database),
        folders=LocalFolderStore,
        default_folder=notes_dir,
        worker=worker,
        gate=gate,
        new_id=lambda: f"r{next(ids)}",
        state_lock=state_lock,
        cache=cache,
    )
    return notebook, worker


@dataclass(frozen=True, slots=True)
class NotebookApi:
    client: httpx2.AsyncClient
    notebook: NotebookService
    worker: NotebookWorker
    notes_dir: Path
    """`VT_NOTES_DIR`: the folder in use while no other is saved. Not created beforehand."""
    provider: Overloaded

    async def drain(self) -> None:
        async with asyncio.timeout(TIMEOUT_S):
            await self.worker.drain()


@pytest.fixture
async def api(
    database: Database, learner_service: LearnerService, tmp_path: Path
) -> AsyncIterator[NotebookApi]:
    provider = Overloaded()
    transport = httpx2.MockTransport(provider)
    chat_models = SdkChatModelFactory(
        openai_http=httpx2.AsyncClient(transport=transport),
        anthropic_http=httpx2.AsyncClient(transport=transport),
        max_retries=0,
    )
    llm = LlmService(
        repository=SqlLlmConfigRepository(database),
        chat_models=chat_models,
        environment=environment_config(
            kind="openai_compatible", base_url="http://llm/v1", model="m", api_key=SecretStr("")
        ),
    )
    notes_dir = tmp_path / "notes"
    notebook, worker = _notebook(database, llm, learner_service, notes_dir)
    container = Container(
        llm=llm,
        learner=learner_service,
        speech=create_autospec(SpeechService, instance=True),
        notebook=notebook,
        library=LibraryService(notebook=notebook, worker=worker, cache=notebook.cache),
    )
    app = create_app(Settings(_env_file=None), container=container)
    await notebook.start()
    try:
        async with httpx2.AsyncClient(
            transport=httpx2.ASGITransport(app=app), base_url="http://test"
        ) as client:
            yield NotebookApi(client, notebook, worker, notes_dir, provider)
    finally:
        await notebook.aclose()
        await chat_models.aclose()


def _view(response: httpx2.Response, status: int = 200) -> NotebookView:
    assert response.status_code == status, response.text
    return NotebookView.model_validate_json(response.content)


# ---------------------------------------------------------------- GET /v1/notebook


async def test_get_notebook_defaults(api: NotebookApi) -> None:
    view = _view(await api.client.get("/v1/notebook"))

    assert view == NotebookView(
        folder=str(api.notes_dir),
        folder_source="environment",
        auto_material=False,
        pending_notes=0,
        pending_requests=0,
        failed_requests=[],
        last_error=None,
        state_rebuilt=False,
    )


# ---------------------------------------------------------------- PUT /v1/notebook


async def test_put_notebook_validates_folder(api: NotebookApi, tmp_path: Path) -> None:
    relative = await api.client.put(
        "/v1/notebook", json={"folder": "relative", "auto_material": True}
    )

    assert relative.status_code == 422
    assert relative.json() == {"detail": RELATIVE}
    # Refused as a whole: the switch was not saved either.
    unchanged = _view(await api.client.get("/v1/notebook"))
    assert (unchanged.folder_source, unchanged.auto_material) == ("environment", False)

    chosen = tmp_path / "learning"  # not there yet: created
    saved = _view(
        await api.client.put("/v1/notebook", json={"folder": str(chosen), "auto_material": True})
    )

    assert (saved.folder, saved.folder_source, saved.auto_material) == (str(chosen), "saved", True)
    assert chosen.is_dir()
    assert _view(await api.client.get("/v1/notebook")) == saved


@pytest.mark.parametrize("folder", [None, "", "   "])
async def test_put_notebook_without_a_folder_goes_back_to_vt_notes_dir(
    api: NotebookApi, tmp_path: Path, folder: str | None
) -> None:
    _view(await api.client.put("/v1/notebook", json={"folder": str(tmp_path / "elsewhere")}))

    reset = _view(
        await api.client.put("/v1/notebook", json={"folder": folder, "auto_material": True})
    )

    assert (reset.folder, reset.folder_source, reset.auto_material) == (
        str(api.notes_dir),
        "environment",
        True,
    )


async def test_put_notebook_refuses_a_folder_that_cannot_be_created(
    api: NotebookApi, tmp_path: Path
) -> None:
    (tmp_path / "a-file").write_text("not a folder", encoding="utf-8")

    response = await api.client.put(
        "/v1/notebook", json={"folder": str(tmp_path / "a-file" / "notes")}
    )

    assert response.status_code == 422
    body = response.json()
    assert list(body) == ["detail"]
    assert body["detail"].startswith("The learning folder could not be used")
    assert _view(await api.client.get("/v1/notebook")).folder_source == "environment"


@pytest.mark.parametrize(
    "folder",
    [
        pytest.param("~no-such-user-vt/notes", id="unknown-users-home"),
        pytest.param("/srv/notes\x00x", id="nul-character"),
    ],
)
async def test_put_notebook_answers_422_for_any_folder_it_cannot_use(
    api: NotebookApi, folder: str
) -> None:
    """Review Focus 4's neighbours: `~name` for a user the system does not know (a typo for
    `~/notes`), or a character no path may hold. Python refuses both outside `OSError`
    (`RuntimeError`, `ValueError`); the learner still gets a 422 with a reason, never a 500,
    and nothing is saved."""
    response = await api.client.put("/v1/notebook", json={"folder": folder})

    assert response.status_code == 422, response.text
    body = response.json()
    assert list(body) == ["detail"]
    assert isinstance(body["detail"], str)
    assert body["detail"]
    assert _view(await api.client.get("/v1/notebook")).folder_source == "environment"


async def test_put_notebook_malformed_body_is_a_validation_problem(api: NotebookApi) -> None:
    long_folder = "/" + "x" * 1024

    response = await api.client.put("/v1/notebook", json={"folder": long_folder})

    assert response.status_code == 422
    issues = response.json()["detail"]
    assert isinstance(issues, list)
    assert issues
    assert long_folder not in response.text  # the body is never echoed back


# ---------------------------------------------------------------- material requests


async def test_request_then_dismiss(api: NotebookApi) -> None:
    posted = await api.client.post("/v1/notebook/requests", json={"text": f"  {REQUEST}  "})

    assert _view(posted, 202).pending_requests == 1

    # The Material provider keeps failing: the request is tried once for the POST, then again
    # each time requests are taken up (after a later Notes pass, or at start), until it fails.
    await api.drain()
    for _ in range(MAX_REQUEST_ATTEMPTS - 1):
        api.worker.enqueue_requests(api.notes_dir)
        await api.drain()

    view = _view(await api.client.get("/v1/notebook"))
    assert view.pending_requests == 0
    [failed] = view.failed_requests
    assert failed.text == REQUEST
    assert "HTTP 503" in failed.error
    assert view.last_error is not None
    assert api.provider.calls == MAX_REQUEST_ATTEMPTS

    dismissed = _view(await api.client.delete(f"/v1/notebook/requests/{failed.id}"))

    assert dismissed.failed_requests == []
    assert _view(await api.client.get("/v1/notebook")).failed_requests == []

    again = await api.client.delete(f"/v1/notebook/requests/{failed.id}")
    unknown = await api.client.delete("/v1/notebook/requests/nope")

    assert again.status_code == 404
    assert again.json() == {"detail": f"No failed request with id {failed.id}."}
    assert unknown.status_code == 404
    assert unknown.json() == {"detail": "No failed request with id nope."}


@pytest.mark.parametrize("text", ["", "   ", "x" * 501])
async def test_request_text_is_validated(api: NotebookApi, text: str) -> None:
    response = await api.client.post("/v1/notebook/requests", json={"text": text})

    assert response.status_code == 422
    assert isinstance(response.json()["detail"], list)
    assert _view(await api.client.get("/v1/notebook")).pending_requests == 0


def _block_tutor_folder(notes_dir: Path, how: str, outside: Path) -> None:
    """`.tutor/` cannot hold `state.json`: a file stands where the folder should be, or the
    folder is a link that leads out of the learning folder."""
    notes_dir.mkdir(parents=True)
    if how == "file":
        (notes_dir / ".tutor").write_text("not a folder", encoding="utf-8")
    else:
        outside.mkdir()
        (notes_dir / ".tutor").symlink_to(outside, target_is_directory=True)


@pytest.mark.parametrize("how", ["file", "link-outside"])
async def test_request_on_a_folder_that_cannot_be_written_is_422(
    api: NotebookApi, tmp_path: Path, how: str
) -> None:
    """Ledger (Task 6 → 9): queueing a request writes `state.json`; a folder that refuses it is
    the learner's to fix (422 with the reason), never a 500. Nothing is queued."""
    _block_tutor_folder(api.notes_dir, how, tmp_path / "outside")

    response = await api.client.post("/v1/notebook/requests", json={"text": REQUEST})

    assert response.status_code == 422
    body = response.json()
    assert list(body) == ["detail"]
    assert isinstance(body["detail"], str)
    assert body["detail"]
    if how == "file":
        assert "could not be written" in body["detail"]
    await api.drain()
    assert api.provider.calls == 0
    assert not (tmp_path / "outside" / "state.json").exists()


# ---------------------------------------------------------------- dismissing on a broken folder

FAILED_ID = "r9"


def _with_a_failed_request(state_dir: Path) -> Path:
    """`state.json`, as an earlier run left it: one request that failed too often."""
    state_dir.mkdir(parents=True)
    failed = FailedRequest(id=FAILED_ID, text=REQUEST, error="The server is overloaded.")
    state = state_dir / "state.json"
    state.write_text(dump_state(NotebookState(failed=[failed])), encoding="utf-8")
    return state


@contextmanager
def _mode(path: Path, mode: int) -> Iterator[None]:
    """`path` with `mode` for the block (tmp_path must still be removable afterwards)."""
    before = path.stat().st_mode
    path.chmod(mode)
    try:
        yield
    finally:
        path.chmod(before)


_NOT_AS_ROOT = pytest.mark.skipif(os.geteuid() == 0, reason="root ignores permissions")


@_NOT_AS_ROOT
async def test_dismiss_on_a_folder_that_cannot_be_written_is_422(api: NotebookApi) -> None:
    """The learning folder became read-only (permissions changed, a read-only mount): the failed
    request is still listed, and dismissing it answers 422 with the reason instead of a 500.
    Nothing changes."""
    state = _with_a_failed_request(api.notes_dir / ".tutor")
    before = state.read_text(encoding="utf-8")

    with _mode(state.parent, 0o555):
        listed = _view(await api.client.get("/v1/notebook"))
        response = await api.client.delete(f"/v1/notebook/requests/{FAILED_ID}")

    assert [failed.id for failed in listed.failed_requests] == [FAILED_ID]
    assert response.status_code == 422
    body = response.json()
    assert list(body) == ["detail"]
    assert "could not be written" in body["detail"]
    assert state.read_text(encoding="utf-8") == before
    after = _view(await api.client.get("/v1/notebook"))
    assert [failed.id for failed in after.failed_requests] == [FAILED_ID]


@_NOT_AS_ROOT
async def test_dismiss_on_a_folder_that_cannot_be_read_is_422(api: NotebookApi) -> None:
    """`state.json` cannot be read: GET says so in `last_error`, and dismissing answers 422
    (whether the id exists cannot be known), not 404 or 500."""
    state = _with_a_failed_request(api.notes_dir / ".tutor")

    with _mode(state, 0o000):
        view = _view(await api.client.get("/v1/notebook"))
        response = await api.client.delete(f"/v1/notebook/requests/{FAILED_ID}")

    assert view.last_error is not None
    assert "cannot be read" in view.last_error
    assert response.status_code == 422
    assert "could not be read" in response.json()["detail"]


async def test_dismiss_through_a_link_out_of_the_folder_is_422(
    api: NotebookApi, tmp_path: Path
) -> None:
    """`.tutor/` is a link that leads out of the learning folder (to another folder's
    bookkeeping): the request is not dismissed there, and the answer is 422 with the reason."""
    outside = tmp_path / "elsewhere"
    state = _with_a_failed_request(outside)
    before = state.read_text(encoding="utf-8")
    api.notes_dir.mkdir()
    (api.notes_dir / ".tutor").symlink_to(outside, target_is_directory=True)

    response = await api.client.delete(f"/v1/notebook/requests/{FAILED_ID}")

    assert response.status_code == 422
    assert response.json() == {"detail": ".tutor/state.json leads outside the learning folder."}
    assert state.read_text(encoding="utf-8") == before


# ---------------------------------------------------------------- GET /v1/notebook/folders
# The folder browser in Settings → Learning (spec: "The folder browser"; plan: Task 4). These
# run on the production wiring (`build_container`), which binds the browser to the local disk.


def _wired(tmp_path: Path, notes_dir: Path) -> Settings:
    """The production wiring, with the database and its key file in `tmp_path` and
    `VT_NOTES_DIR` at `notes_dir`."""
    return Settings(
        _env_file=None,
        database_url=f"sqlite:///{tmp_path}/voice-tutor.db",
        secret_key_file=tmp_path / "secret.key",
        keyring=False,
        notes_dir=notes_dir,
    )


@asynccontextmanager
async def _browsing(settings: Settings) -> AsyncIterator[httpx2.AsyncClient]:
    async with build_container(settings) as container:
        app = create_app(settings, container=container)
        async with httpx2.AsyncClient(
            transport=httpx2.ASGITransport(app=app), base_url="http://test"
        ) as client:
            yield client


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """The api user's home, in a temp dir: folders, a hidden one, and a file."""
    folder = tmp_path / "home"
    for name in ["Documents", "apuntes", ".config", "Zeta"]:
        (folder / name).mkdir(parents=True)
    (folder / "notes.txt").write_text("a file, not a folder", encoding="utf-8")
    monkeypatch.setenv("HOME", str(folder))
    return folder


def _make_learning_folder(notes_dir: Path) -> None:
    for name in ["sessions", "Zeta", "alpha", ".tutor"]:
        (notes_dir / name).mkdir(parents=True)
    (notes_dir / "progress.md").write_text("---\ntype: progress\n---\n", encoding="utf-8")


def _listing(response: httpx2.Response) -> FolderListing:
    assert response.status_code == 200, response.text
    return FolderListing.model_validate_json(response.content)


async def test_folders_start_at_the_folder_in_use(tmp_path: Path, home: Path) -> None:
    """Folder names only (no files, no dot-folders), sorted ignoring case."""
    notes_dir = tmp_path / "notes"
    _make_learning_folder(notes_dir)

    async with _browsing(_wired(tmp_path, notes_dir)) as client:
        listing = _listing(await client.get("/v1/notebook/folders"))

    assert listing == FolderListing(
        path=str(notes_dir), parent=str(tmp_path), folders=["alpha", "sessions", "Zeta"]
    )


async def test_folders_start_at_home_while_the_folder_in_use_is_missing(
    tmp_path: Path, home: Path
) -> None:
    notes_dir = tmp_path / "notes"  # not created: `VT_NOTES_DIR` before the first conversation

    async with _browsing(_wired(tmp_path, notes_dir)) as client:
        listing = _listing(await client.get("/v1/notebook/folders"))

    assert listing == FolderListing(
        path=str(home), parent=str(tmp_path), folders=["apuntes", "Documents", "Zeta"]
    )
    assert not notes_dir.exists(), "browsing never creates the learning folder"


async def test_folders_start_at_the_saved_folder(tmp_path: Path, home: Path) -> None:
    notes_dir = tmp_path / "notes"
    _make_learning_folder(notes_dir)
    saved = tmp_path / "saved"
    (saved / "B1").mkdir(parents=True)

    async with _browsing(_wired(tmp_path, notes_dir)) as client:
        put = await client.put("/v1/notebook", json={"folder": str(saved)})
        listing = _listing(await client.get("/v1/notebook/folders"))

    assert put.status_code == 200, put.text
    assert listing == FolderListing(path=str(saved), parent=str(tmp_path), folders=["B1"])


async def test_folders_of_a_given_folder(tmp_path: Path, home: Path) -> None:
    notes_dir = tmp_path / "notes"
    _make_learning_folder(notes_dir)

    async with _browsing(_wired(tmp_path, notes_dir)) as client:
        listing = _listing(await client.get("/v1/notebook/folders", params={"path": str(home)}))
        root = _listing(await client.get("/v1/notebook/folders", params={"path": "/"}))

    assert listing == FolderListing(
        path=str(home), parent=str(tmp_path), folders=["apuntes", "Documents", "Zeta"]
    )
    assert (root.path, root.parent) == ("/", None)


@pytest.mark.parametrize("name", ["notes.txt", "missing"], ids=["a-file", "missing"])
async def test_folders_of_something_that_is_not_a_readable_folder_is_422(
    tmp_path: Path, home: Path, name: str
) -> None:
    """The dialog shows the reason and stays usable; no other folder is listed instead."""
    target = home / name

    async with _browsing(_wired(tmp_path, tmp_path / "notes")) as client:
        response = await client.get("/v1/notebook/folders", params={"path": str(target)})

    assert response.status_code == 422, response.text
    body = response.json()
    assert list(body) == ["detail"]
    assert isinstance(body["detail"], str)
    assert str(target) in body["detail"]


async def test_folders_with_a_relative_vt_notes_dir_are_absolute(
    tmp_path: Path, home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`VT_NOTES_DIR=data/notes` starts where the api runs; the browser still shows (and hands
    back) an absolute path, the only kind Settings can save."""
    cwd = tmp_path / "cwd"
    (cwd / "data/notes/sessions").mkdir(parents=True)
    monkeypatch.chdir(cwd)

    async with _browsing(_wired(tmp_path, Path("data/notes"))) as client:
        listing = _listing(await client.get("/v1/notebook/folders"))

    assert Path(listing.path).is_absolute()
    assert listing == FolderListing(
        path=str(cwd / "data/notes"), parent=str(cwd / "data"), folders=["sessions"]
    )


@pytest.mark.parametrize(
    ("given", "inside"), [("~", ""), ("~/Documents", "Documents")], ids=["home", "inside-home"]
)
async def test_folders_of_the_api_users_home(
    tmp_path: Path, home: Path, given: str, inside: str
) -> None:
    """`~` is the home of the user the api runs as: its absolute path comes back, the only kind
    Settings can save."""
    (home / "Documents/B1").mkdir()

    async with _browsing(_wired(tmp_path, tmp_path / "notes")) as client:
        listing = _listing(await client.get("/v1/notebook/folders", params={"path": given}))

    if inside:
        assert listing == FolderListing(path=str(home / inside), parent=str(home), folders=["B1"])
    else:
        assert listing == FolderListing(
            path=str(home), parent=str(tmp_path), folders=["apuntes", "Documents", "Zeta"]
        )


async def test_folders_of_an_unknown_users_home_is_422(tmp_path: Path, home: Path) -> None:
    async with _browsing(_wired(tmp_path, tmp_path / "notes")) as client:
        response = await client.get(
            "/v1/notebook/folders", params={"path": "~no-such-user-for-the-tests"}
        )

    assert response.status_code == 422, response.text
    body = response.json()
    assert list(body) == ["detail"]
    assert "~no-such-user-for-the-tests" in body["detail"]


async def test_folders_without_a_folder_browser_is_422(api: NotebookApi) -> None:
    """An api built without the browser (this fixture's service has none) says so: never a
    500, and no folder is listed."""
    response = await api.client.get("/v1/notebook/folders")

    assert response.status_code == 422, response.text
    assert "Browsing folders is not available" in response.json()["detail"]
