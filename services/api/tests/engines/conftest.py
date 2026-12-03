"""The real engines: the pinned `llama-server` and `whisper-server`, with small models.

`uv run pytest -m engines services/api/tests/engines` runs them, after `just engines`.

- **The marker.** Every test in this folder gets the `engines` marker, so `just test-py` (which
  deselects `engines`) never runs them.
- **The binaries** come from `VT_TEST_ENGINES_DIR` (default `<repo>/.engines`, which
  `just engines` fills): `llama/llama-server[.exe]` and `whisper/whisper-server[.exe]`.
  - A test whose binary is missing skips, and says which file it looked for.
  - Under CI (`CI` set) it fails instead: a job whose every test skipped would pass.
- **The models** are downloaded once, at pinned revisions, into `VT_TEST_MODELS_DIR` (default
  `~/.cache/voice-tutor-test-models`, a Hugging Face cache): 649 MB (619 MiB) the first time.
  - `ggml-tiny.en-q8_0.bin` (42 MiB) for whisper.cpp, run directly;
  - `ggml-base.en-q8_0.bin` (78 MiB) and `ggml-base.en.bin` (141 MiB), the two lightest
    recognition models of the api's local catalog, for the api in local mode (the catalog has
    no tiny model, so the api cannot select one);
  - Kokoro, `ggml-org/Kokoro-82M-GGUF` (the model and its `mmproj`, 258 MiB);
  - SmolLM2 135M Instruct, Q4_K_M (101 MiB), a chat model with a chat template.
- **The models folder** sits under a user name with a space and accents, as in
  `C:\\Users\\José Pérez\\…` (Review Focus 1). The preset and every model path go through it.
- **The engines** run on free `127.0.0.1` ports.
  - The fixtures wait for each engine's health route.
  - They always stop the engine and what it started (the router's model instances), even when
    the start or the test fails.
  - Each engine writes to a log file; a failing test's report ends with the log's last lines.
- **The api in local mode** (`local_api`, `local_apps`) runs as the desktop app starts it: see
  "The api in local mode" below.

Both variables are read once, at import: the api tests' `_isolated_env` hides every `VT_*`
variable from the tests themselves.
"""

import contextlib
import json
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import time
from collections.abc import Generator, Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import httpx2
import pytest
from huggingface_hub import hf_hub_download
from websockets.sync.client import ClientConnection, connect

from vt_api.domain.local_models import LOCAL_CHAT
from vt_api.domain.speech import (
    KOKORO_MMPROJ_FILE,
    KOKORO_MODEL_FILE,
    LOCAL_BASE_Q8,
    LOCAL_VOICE,
    entry_for,
    split_model_id,
)

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
ENGINES_DIR = Path(os.environ.get("VT_TEST_ENGINES_DIR") or REPO / ".engines")
MODELS_DIR = Path(
    os.environ.get("VT_TEST_MODELS_DIR") or Path.home() / ".cache" / "voice-tutor-test-models"
)
EXE = ".exe" if sys.platform == "win32" else ""

KOKORO_ALIAS = "kokoro"
CHAT_ALIAS = "chat"
"""The router's names for its two models: the `model` of each request."""

START_TIMEOUT_S = 120.0
"""whisper-server loads its model before it listens; a CI runner is slow."""
HEALTH_TIMEOUT_S = 2.0
STOP_TIMEOUT_S = 15.0
LOG_TAIL_LINES = 80


@dataclass(frozen=True, slots=True)
class HubFile:
    """A file on Hugging Face, at a commit: the same file on every run, and a cached one needs
    no network."""

    repo: str
    revision: str
    filename: str

    def download(self) -> Path:
        """The file in `MODELS_DIR`, downloaded the first time."""
        path = hf_hub_download(
            self.repo, self.filename, revision=self.revision, cache_dir=MODELS_DIR
        )
        return Path(path)


WHISPER_REVISION = "5359861c739e955e79d9a303bcbc70fb988958b1"
WHISPER_MODEL = HubFile("ggerganov/whisper.cpp", WHISPER_REVISION, "ggml-tiny.en-q8_0.bin")
BASE_Q8_MODEL = HubFile("ggerganov/whisper.cpp", WHISPER_REVISION, "ggml-base.en-q8_0.bin")
"""The api's lightest local recognition model (`LOCAL_BASE_Q8`): the one the api selects."""
BASE_MODEL = HubFile("ggerganov/whisper.cpp", WHISPER_REVISION, "ggml-base.en.bin")
"""The next lightest one, `whispercpp-base-en`: the other side of a model switch."""
KOKORO_REVISION = "ed4a98eab16351c7d803ff011e88267a5b036666"
KOKORO_MODEL = HubFile("ggml-org/Kokoro-82M-GGUF", KOKORO_REVISION, "Kokoro-82M-F32.gguf")
KOKORO_MMPROJ = HubFile("ggml-org/Kokoro-82M-GGUF", KOKORO_REVISION, "mmproj-Kokoro-82M-F16.gguf")
CHAT_MODEL = HubFile(
    "bartowski/SmolLM2-135M-Instruct-GGUF",
    "09816acd5d99df7be770d85ea30822623dab342c",
    "SmolLM2-135M-Instruct-Q4_K_M.gguf",
)


@dataclass(frozen=True, slots=True)
class Engine:
    """A running engine: `pid` is its process, `base_url` its root, and `key` the API key it
    requires, if any."""

    name: str
    pid: int
    base_url: str
    log: Path
    key: str | None = None

    @property
    def auth(self) -> dict[str, str]:
        """The headers that carry the key."""
        return {"Authorization": f"Bearer {self.key}"} if self.key else {}

    def log_tail(self, lines: int = LOG_TAIL_LINES) -> str:
        if not self.log.exists():
            return "(no log)"
        text = self.log.read_text(encoding="utf-8", errors="replace")
        return "\n".join(text.splitlines()[-lines:])


# ---------------------------------------------------------------- hooks


@pytest.hookimpl(tryfirst=True)
def pytest_collection_modifyitems(items: list[pytest.Item]) -> None:
    """Runs before `-m` deselects, so the default `-m "not engines"` leaves these tests out."""
    for item in items:
        if item.path.is_relative_to(HERE):
            item.add_marker(pytest.mark.engines)


@pytest.hookimpl(wrapper=True)
def pytest_runtest_makereport(
    item: pytest.Item,
) -> Generator[None, pytest.TestReport, pytest.TestReport]:
    """A failing test's report ends with the last lines of each engine it used."""
    report = yield
    if report.failed and isinstance(item, pytest.Function):
        for value in item.funcargs.values():
            if isinstance(value, Engine):
                report.sections.append((f"{value.name} log ({value.log})", value.log_tail()))
            apis = [value] if isinstance(value, LocalApi) else []
            if isinstance(value, LocalApps):
                apis = value.started
            for api in apis:
                report.sections.extend(api.log_sections())
    return report


# ---------------------------------------------------------------- binaries and models


def _binary(engine: str) -> Path:
    path = ENGINES_DIR / engine / f"{engine}-server{EXE}"
    if not path.is_file():
        reason = (
            f"{path} is missing: `just engines` fetches it, or VT_TEST_ENGINES_DIR names a folder "
            "laid out like .engines"
        )
        if os.environ.get("CI"):
            pytest.fail(f"{reason}. CI runs these tests, so they need it there", pytrace=False)
        pytest.skip(reason)
    return path


@pytest.fixture(scope="session")
def llama_server() -> Path:
    return _binary("llama")


@pytest.fixture(scope="session")
def whisper_server() -> Path:
    return _binary("whisper")


@pytest.fixture(scope="session")
def kokoro_files() -> tuple[Path, Path]:
    """Kokoro's model and its `mmproj`, which together speak."""
    return KOKORO_MODEL.download(), KOKORO_MMPROJ.download()


@pytest.fixture(scope="session")
def chat_file() -> Path:
    return CHAT_MODEL.download()


@pytest.fixture(scope="session")
def whisper_file() -> Path:
    return WHISPER_MODEL.download()


@pytest.fixture(scope="module")
def user_folder(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """A models folder under a user name with a space and accents. Engine logs go next to it."""
    folder = tmp_path_factory.mktemp("users") / "José Pérez" / "voice-tutor" / "models"
    folder.mkdir(parents=True)
    return folder


def _place(file: Path, folder: Path) -> Path:
    """`file` in `folder`: a link where the OS allows one, else a copy."""
    placed = folder / file.name
    try:
        placed.symlink_to(file.resolve())
    except OSError:  # Windows without the symlink privilege
        shutil.copyfile(file, placed)
    return placed


def _preset(models: Mapping[str, Mapping[str, Path]]) -> str:
    """llama.cpp's preset file (tools/server/README.md, "Model presets"): a section per model,
    named by the alias that requests use, whose keys are command-line options without dashes.

    A value has no quotes and no escapes: it runs to the end of the line, and `;` or `#` starts a
    comment (common/preset.cpp). A path is written as it is, spaces and accents included.
    """
    lines = ["version = 1"]
    for alias, options in models.items():
        lines += ["", f"[{alias}]"]
        for key, path in options.items():
            assert not set(str(path)) & set(";#\r\n"), f"a preset cannot hold {path}"
            lines.append(f"{key} = {path}")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- engines


def _free_port() -> int:
    """A port nothing listens on now. Another process could take it before the engine does; the
    start then fails with the engine's own message."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
        return port


def _environment(scratch: Path, extra: Mapping[str, str]) -> dict[str, str]:
    """This environment plus `extra`, without what would change the engines behind the tests'
    back:
    - `LLAMA_*` variables, which set llama-server's options (`LLAMA_ARG_PORT`, `LLAMA_API_KEY`…);
    - the developer's llama.cpp cache, whose models the router would list (`LLAMA_CACHE`);
    - their llama.cpp config file (`~/.config/llama.cpp/config.ini` on Linux)."""
    environment = {
        name: value for name, value in os.environ.items() if not name.startswith("LLAMA_")
    }
    environment["LLAMA_CACHE"] = str(scratch / "llama-cache")
    if sys.platform != "win32":
        environment["XDG_CONFIG_HOME"] = str(scratch / "config")
    return environment | dict(extra)


def _stop(process: subprocess.Popen[bytes]) -> None:
    """Stops the engine and every process it started, even one that does not answer."""
    if sys.platform == "win32":
        subprocess.run(  # noqa: S603 (fixed arguments)
            ["taskkill", "/F", "/T", "/PID", str(process.pid)],  # noqa: S607 (a Windows command)
            capture_output=True,
            check=False,
        )
        process.wait()
        return
    with contextlib.suppress(ProcessLookupError):
        os.killpg(process.pid, signal.SIGTERM)  # the router stops its model instances
    with contextlib.suppress(subprocess.TimeoutExpired):
        process.wait(timeout=STOP_TIMEOUT_S)
    with contextlib.suppress(ProcessLookupError):
        os.killpg(process.pid, signal.SIGKILL)  # whatever is left of its group
    process.wait()


def _wait_until_healthy(process: subprocess.Popen[bytes], engine: Engine, health: str) -> None:
    deadline = time.monotonic() + START_TIMEOUT_S
    while True:
        if (status := process.poll()) is not None:
            pytest.fail(
                f"{engine.name} exited with status {status} before it was healthy. "
                f"Its log, {engine.log}:\n{engine.log_tail()}",
                pytrace=False,
            )
        with contextlib.suppress(httpx2.TransportError):
            response = httpx2.get(f"{engine.base_url}{health}", timeout=HEALTH_TIMEOUT_S)
            if response.status_code == httpx2.codes.OK:
                return
        if time.monotonic() > deadline:
            pytest.fail(
                f"{engine.name} was not healthy on {health} after {START_TIMEOUT_S:.0f} s. "
                f"Its log, {engine.log}:\n{engine.log_tail()}",
                pytrace=False,
            )
        time.sleep(0.2)


@contextlib.contextmanager
def _running(
    name: str,
    argv: Sequence[str],
    *,
    port: int,
    health: str,
    scratch: Path,
    key: str | None = None,
    env: Mapping[str, str] | None = None,
) -> Iterator[Engine]:
    """Starts an engine in its own process group, with `env` added to its environment, and
    waits until `health` answers 200."""
    log_file = scratch / f"{name}.log"
    environment = _environment(scratch, env or {})
    with log_file.open("wb") as log:
        if sys.platform == "win32":
            process = subprocess.Popen(  # noqa: S603 (the pinned engine, with arguments built here)
                argv,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                env=environment,
                creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
            )
        else:
            process = subprocess.Popen(  # noqa: S603 (the pinned engine, with arguments built here)
                argv,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                env=environment,
                start_new_session=True,
            )
    engine = Engine(name, process.pid, f"http://127.0.0.1:{port}", log_file, key)
    try:
        _wait_until_healthy(process, engine, health)
        yield engine
    finally:
        _stop(process)


@pytest.fixture(scope="module")
def router(
    llama_server: Path, kokoro_files: tuple[Path, Path], chat_file: Path, user_folder: Path
) -> Iterator[Engine]:
    """`llama-server` in router mode, with a preset: Kokoro as `kokoro` and the chat model as
    `chat`, loaded on their first request.

    It requires a new random key, given in its environment (`LLAMA_API_KEY`) and not as
    `--api-key`: its model instances inherit the variable and require the key too, where
    `--api-key` leaves them open (the Task 1 ruling).
    """
    kokoro, mmproj = (_place(file, user_folder) for file in kokoro_files)
    preset = user_folder / "models.ini"
    preset.write_text(
        _preset(
            {
                KOKORO_ALIAS: {"model": kokoro, "mmproj": mmproj},
                CHAT_ALIAS: {"model": _place(chat_file, user_folder)},
            }
        ),
        encoding="utf-8",
    )
    key = secrets.token_urlsafe(32)
    port = _free_port()
    argv = [
        str(llama_server),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--models-preset",
        str(preset),
    ]
    with _running(
        "llama-server",
        argv,
        port=port,
        health="/health",
        scratch=user_folder.parent,
        key=key,
        env={"LLAMA_API_KEY": key},
    ) as engine:
        yield engine


@pytest.fixture(scope="module")
def whisper(whisper_server: Path, whisper_file: Path, user_folder: Path) -> Iterator[Engine]:
    """`whisper-server` with the tiny English model, under the routes the api's adapter uses:
    `/v1/audio/transcriptions`, `/v1/load` and `/v1/health`. whisper-server has no API key."""
    model = _place(whisper_file, user_folder)
    port = _free_port()
    argv = [
        str(whisper_server),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--request-path",
        "/v1",
        "--inference-path",
        "/audio/transcriptions",
        "--model",
        str(model),
    ]
    with _running(
        "whisper-server", argv, port=port, health="/v1/health", scratch=user_folder.parent
    ) as engine:
        yield engine


# ---------------------------------------------------------------- the api in local mode
#
# `python -m vt_api` in a child process, as the desktop app starts it (spec: "Tauri: the local
# backend"): its stdin a pipe (the lifeline), loopback on a free port, the engines from
# `ENGINES_DIR`, and every path under the app's data folder, which sits under "José Pérez"
# (Review Focus 1). Its environment is this one without any `VT_*` or `LLAMA_*` variable, and its
# working folder holds no `.env`. `HF_HUB_OFFLINE` makes any download fail loudly instead of
# fetching hundreds of megabytes behind the test's back: every model is installed beforehand.
#
# The models are laid out in the data folder's `models/` as the Hugging Face cache holds them
# (`models--org--name/refs/main`, `snapshots/<commit>/<file>`), linked from the test models:
# - recognition: `ggml-base.en-q8_0.bin` and `ggml-base.en.bin`. The api's local catalog has no
#   tiny model, and the default (small.en q8, 252 MiB) is not installed: the api runs the model
#   chosen through `PUT /v1/speech/settings`, as a learner chooses it;
# - the voice: Kokoro, the whole repository at its commit;
# - the chat model: SmolLM2 135M, under the small tier's id
#   (`ggml-org/gemma-3-1b-it-GGUF/gemma-3-1b-it-Q4_K_M.gguf`, 769 MiB). The api serves only the
#   chat models of its list, each under its tier's alias: there is no other way in.
#
# `LocalApps.ready()` is an api after its first run: a first launch chooses base.en q8 and then
# "On this computer", small tier (`POST /v1/setup`: nothing to download, so it only assigns the
# conversation to the tier), and exits as the app closes it. A second launch on the same folder
# is the api the tests use: the app's next start, on the saved choices, so both engines are
# the ones the api started by itself.

API_START_S = 60.0
"""Until `/healthz` answers: the api opens its database, then starts the engines in the
background."""
API_EXIT_S = 15.0
"""What the desktop app waits after closing the api's stdin, before it kills the process tree."""
REQUEST_TIMEOUT_S = 300.0
"""A request that loads a model (the first chat reply, Kokoro's first sentence) on a CI runner's
CPU."""
SETUP_TIMEOUT_S = 30.0
POLL_S = 0.25
MIC_FRAME_BYTES = 3200
"""100 ms of microphone audio (PCM16, mono, 16 kHz), as the app sends it."""
TURN_ERRORS = frozenset(
    {
        "bad_event",
        "not_started",
        "llm_failed",
        "stt_failed",
        "tts_failed",
        "no_speech",
        "audio_too_short",
        "speech_model_missing",
        "speech_engine_unavailable",
    }
)
"""Error events that end a turn (or say a model is missing). `corrections_failed` is not one:
a 135M chat model may well fail to correct."""


def _catalog_id(model_id: str) -> str:
    """`model_id`, checked against the api's catalog: the layout below follows it."""
    assert entry_for(model_id) is not None, f"{model_id} is not in the api's catalog"
    return model_id


RECOGNITION = _catalog_id(LOCAL_BASE_Q8.model_id)
"""Recognition after the first run: base.en q8, the lightest model of the local catalog."""
OTHER_RECOGNITION = _catalog_id(f"ggerganov/whisper.cpp/{BASE_MODEL.filename}")
"""base.en: the other side of a model switch (`whispercpp-base-en`)."""
SMALL_CHAT = next(entry for entry in LOCAL_CHAT if entry.tier == "small")
"""The tier SmolLM2 stands in for; the router serves it as `SMALL_CHAT.alias`."""


@dataclass(frozen=True, slots=True)
class AppModels:
    """The test models' files (in `MODELS_DIR`) that the api is given."""

    recognition: Path
    other_recognition: Path
    kokoro: Path
    mmproj: Path
    chat: Path


@pytest.fixture(scope="session")
def app_models(kokoro_files: tuple[Path, Path], chat_file: Path) -> AppModels:
    kokoro, mmproj = kokoro_files
    return AppModels(BASE_Q8_MODEL.download(), BASE_MODEL.download(), kokoro, mmproj, chat_file)


@dataclass(frozen=True, slots=True)
class DataFolder:
    """The app's data folder (Tauri's `app_data_dir`), laid out as the desktop app sets it."""

    root: Path

    @property
    def models(self) -> Path:
        return self.root / "models"

    @property
    def logs(self) -> Path:
        return self.root / "logs"

    @property
    def notes(self) -> Path:
        return self.root / "notes"

    @property
    def run(self) -> Path:
        """Where the api writes the router's preset (`<models>/../run`)."""
        return self.root / "run"

    @property
    def database(self) -> Path:
        return self.root / "voice-tutor.db"

    @property
    def secret_key(self) -> Path:
        return self.root / "secret.key"

    @property
    def console(self) -> Path:
        """The api's stdout and stderr (the app keeps them nowhere; the tests keep them here)."""
        return self.root / "console.log"


def _link(source: Path, target: Path) -> None:
    """`target` is `source`: a symbolic link where the OS allows one, else a hard link, else a
    copy (Windows without the symlink privilege, another volume)."""
    real = source.resolve()
    try:
        target.symlink_to(real)
    except OSError:
        try:
            target.hardlink_to(real)
        except OSError:
            shutil.copyfile(real, target)


def _install(models: Path, repo_id: str, revision: str, files: Mapping[str, Path]) -> None:
    """`files` (name → test model) as the Hugging Face cache holds `repo_id` at `revision`."""
    folder = models / f"models--{repo_id.replace('/', '--')}"
    (folder / "refs").mkdir(parents=True, exist_ok=True)
    (folder / "refs" / "main").write_text(revision, encoding="utf-8")
    snapshot = folder / "snapshots" / revision
    snapshot.mkdir(parents=True, exist_ok=True)
    for name, source in files.items():
        _link(source, snapshot / name)


def _single_file(model_id: str) -> tuple[str, str]:
    repo_id, file = split_model_id(model_id)
    assert file is not None, model_id
    return repo_id, file


def _data_folder(tmp_path_factory: pytest.TempPathFactory, models: AppModels) -> DataFolder:
    """A new data folder under "José Pérez", with every model installed and nothing chosen."""
    data = DataFolder(tmp_path_factory.mktemp("app") / "José Pérez" / "data")
    data.models.mkdir(parents=True)
    whisper_repo, base_q8 = _single_file(RECOGNITION)
    _, base = _single_file(OTHER_RECOGNITION)
    _install(
        data.models,
        whisper_repo,
        WHISPER_REVISION,
        {base_q8: models.recognition, base: models.other_recognition},
    )
    _install(
        data.models,
        LOCAL_VOICE.model_id,
        KOKORO_REVISION,
        {KOKORO_MODEL_FILE: models.kokoro, KOKORO_MMPROJ_FILE: models.mmproj},
    )
    chat_repo, chat_file = _single_file(SMALL_CHAT.model_id)
    _install(data.models, chat_repo, CHAT_MODEL.revision, {chat_file: models.chat})
    return data


def _api_environment(data: DataFolder, port: int) -> dict[str, str]:
    """What the desktop app gives the api, on this machine's environment without `VT_*` (and
    without `LLAMA_*`, which the api strips from the engines' anyway)."""
    inherited = {
        name: value
        for name, value in os.environ.items()
        if not name.upper().startswith(("VT_", "LLAMA_"))
    }
    return inherited | {
        "VT_HOST": "127.0.0.1",
        "VT_PORT": str(port),
        "VT_LOCAL_ENGINES_DIR": str(ENGINES_DIR),
        "VT_SPEECH_MODELS_DIR": str(data.models),
        "VT_LOG_DIR": str(data.logs),
        # Three slashes and the path: four on POSIX (`/tmp/…`), `sqlite:///C:/…` on Windows.
        "VT_DATABASE_URL": f"sqlite:///{data.database.as_posix()}",
        "VT_SECRET_KEY_FILE": str(data.secret_key),
        "VT_KEYRING": "false",
        "VT_NOTES_DIR": str(data.notes),
        "HF_HUB_OFFLINE": "1",
    }


def _tail(path: Path, lines: int = LOG_TAIL_LINES) -> str:
    if not path.exists():
        return f"(no {path.name})"
    return "\n".join(path.read_text(encoding="utf-8", errors="replace").splitlines()[-lines:])


# ---------------------------------------------------------------- processes, on Linux and Windows


@dataclass(frozen=True, slots=True)
class ProcessInfo:
    pid: int
    parent: int
    name: str
    """The program, without `.exe`: `llama-server`, `whisper-server`."""
    argv: tuple[str, ...]
    """Its command line on Linux; empty on Windows (the process snapshot has none)."""


def _linux_processes() -> dict[int, ProcessInfo]:
    found: dict[int, ProcessInfo] = {}
    for folder in Path("/proc").iterdir():
        if not folder.name.isdigit():
            continue
        with contextlib.suppress(OSError, IndexError, ValueError):  # one that ended meanwhile
            stat = (folder / "stat").read_text(encoding="utf-8", errors="replace")
            parent = int(stat.rsplit(")", 1)[1].split()[1])
            raw = (folder / "cmdline").read_bytes().decode("utf-8", errors="replace")
            argv = tuple(arg for arg in raw.split("\0") if arg)
            command = stat[stat.index("(") + 1 : stat.rindex(")")]
            name = Path(argv[0]).name if argv else command
            found[int(folder.name)] = ProcessInfo(int(folder.name), parent, name, argv)
    return found


def _linux_alive(pid: int) -> bool:
    """A zombie (ended, not yet reaped) is not alive."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return stat.rpartition(")")[2].split()[0] not in {"Z", "X"}


if sys.platform == "win32":  # the Windows job runs the lifetime tests
    import ctypes
    from ctypes import wintypes

    _TH32CS_SNAPPROCESS = 0x00000002
    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
    _STILL_ACTIVE = 259
    _INVALID_HANDLE = ctypes.c_void_p(-1).value

    class _ProcessEntry(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    _kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    _kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_ProcessEntry)]
    _kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_ProcessEntry)]
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

    def _windows_processes() -> dict[int, ProcessInfo]:
        snapshot = _kernel32.CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0)
        if snapshot in (None, _INVALID_HANDLE):
            raise ctypes.WinError(ctypes.get_last_error())
        found: dict[int, ProcessInfo] = {}
        try:
            entry = _ProcessEntry()
            entry.dwSize = ctypes.sizeof(_ProcessEntry)
            more = _kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
            while more:
                name = entry.szExeFile
                if name.lower().endswith(".exe"):
                    name = name[: -len(".exe")]
                pid = int(entry.th32ProcessID)
                found[pid] = ProcessInfo(pid, int(entry.th32ParentProcessID), name, ())
                more = _kernel32.Process32NextW(snapshot, ctypes.byref(entry))
        finally:
            _kernel32.CloseHandle(snapshot)
        return found

    def _windows_alive(pid: int) -> bool:
        handle = _kernel32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return False
        try:
            code = wintypes.DWORD()
            if not _kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return False
            return code.value == _STILL_ACTIVE
        finally:
            _kernel32.CloseHandle(handle)


def all_processes() -> dict[int, ProcessInfo]:
    if sys.platform == "win32":
        return _windows_processes()
    return _linux_processes()


def alive(pid: int) -> bool:
    if sys.platform == "win32":
        return _windows_alive(pid)
    return _linux_alive(pid)


def descendants(pid: int) -> list[ProcessInfo]:
    """Every process `pid` started, and those they started."""
    table = all_processes()
    found: dict[int, ProcessInfo] = {}
    frontier = {pid}
    while frontier:
        children = {p.pid: p for p in table.values() if p.parent in frontier and p.pid not in found}
        found |= children
        frontier = set(children)
    return list(found.values())


def kill_process(pid: int) -> None:
    """SIGKILL on Linux, `TerminateProcess` on Windows: no chance to clean up."""
    with contextlib.suppress(OSError):  # it ended meanwhile
        if sys.platform == "win32":
            os.kill(pid, signal.SIGTERM)  # TerminateProcess
        else:
            os.kill(pid, signal.SIGKILL)


def left_after(pids: Iterable[int], seconds: float) -> set[int]:
    """The processes of `pids` still alive after `seconds` (or sooner, once none is)."""
    pids = set(pids)
    deadline = time.monotonic() + seconds
    while (left := {pid for pid in pids if alive(pid)}) and time.monotonic() < deadline:
        time.sleep(0.1)
    return left


# ---------------------------------------------------------------- the api and its conversations


class Conversation:
    """`/ws/session` from the app's side: JSON events in text frames, audio in binary ones."""

    def __init__(self, socket: ClientConnection) -> None:
        self._socket = socket
        self.events: list[dict[str, Any]] = []
        """Every event received so far, for failure messages."""

    def send(self, kind: str, **fields: Any) -> None:
        self._socket.send(json.dumps({"v": 1, "type": kind, **fields}))

    def say(self, pcm: bytes) -> None:
        """Microphone audio (PCM16, mono, 16 kHz) in 100 ms frames, then the end of the turn."""
        for start in range(0, len(pcm), MIC_FRAME_BYTES):
            self._socket.send(pcm[start : start + MIC_FRAME_BYTES])
        self.send("input.commit")

    def wait_for(
        self, kind: str, *, timeout: float = REQUEST_TIMEOUT_S
    ) -> tuple[dict[str, Any], list[bytes]]:
        """Read until the event `kind`: returns it and the audio frames received before it. An
        error event that ends the turn fails the test."""
        frames: list[bytes] = []
        deadline = time.monotonic() + timeout
        while True:
            try:
                message = self._socket.recv(timeout=max(deadline - time.monotonic(), 0.0))
            except TimeoutError:
                pytest.fail(f"no {kind!r} in {timeout:.0f} s; events: {self.events}")
            if isinstance(message, bytes):
                frames.append(message)
                continue
            event: dict[str, Any] = json.loads(message)
            self.events.append(event)
            if event["type"] == "error" and event["code"] in TURN_ERRORS:
                pytest.fail(f"error event while waiting for {kind!r}: {event}; all: {self.events}")
            if event["type"] == kind:
                return event, frames


class LocalApi:
    """One api process in local mode, on its data folder."""

    def __init__(self, data: DataFolder, port: int, process: subprocess.Popen[bytes]) -> None:
        self.data = data
        self.port = port
        self.process = process
        self.base_url = f"http://127.0.0.1:{port}"
        self.http = httpx2.Client(
            base_url=self.base_url, timeout=REQUEST_TIMEOUT_S, trust_env=False
        )
        self._seen: set[int] = set()
        """Every engine pid seen: whatever of them a failed test leaves running is killed."""

    @property
    def pid(self) -> int:
        return self.process.pid

    # ------------------------------------------------------------ requests

    def get(self, path: str, **kwargs: Any) -> httpx2.Response:
        return self.http.get(path, **kwargs)

    def post(self, path: str, **kwargs: Any) -> httpx2.Response:
        return self.http.post(path, **kwargs)

    def put(self, path: str, **kwargs: Any) -> httpx2.Response:
        return self.http.put(path, **kwargs)

    def delete(self, path: str, **kwargs: Any) -> httpx2.Response:
        return self.http.delete(path, **kwargs)

    def engine_states(self) -> dict[str, dict[str, Any]]:
        """`GET /v1/system`'s engines, by name: `router` and `recognition`."""
        response = self.get("/v1/system")
        assert response.status_code == httpx2.codes.OK, response.text
        return {engine["engine"]: engine for engine in response.json()["engines"]}

    def wait_until_up(self) -> None:
        deadline = time.monotonic() + API_START_S
        while True:
            if (code := self.process.poll()) is not None:
                pytest.fail(f"the api exited with {code} before it answered:\n{self.log_text()}")
            with contextlib.suppress(httpx2.TransportError):
                if self.get("/healthz", timeout=HEALTH_TIMEOUT_S).status_code == httpx2.codes.OK:
                    return
            if time.monotonic() > deadline:
                pytest.fail(f"the api did not answer in {API_START_S:.0f} s:\n{self.log_text()}")
            time.sleep(0.1)

    def wait_until_running(self, *engines: str, timeout: float = START_TIMEOUT_S) -> None:
        deadline = time.monotonic() + timeout
        while True:
            if (code := self.process.poll()) is not None:
                pytest.fail(f"the api exited with {code}:\n{self.log_text()}")
            states = self.engine_states()
            if all(states[name]["state"] == "running" for name in engines):
                return
            failed = {name: states[name] for name in engines if states[name]["state"] == "failed"}
            if failed or time.monotonic() > deadline:
                pytest.fail(f"engines not running: {states}\n{self.log_text()}")
            time.sleep(POLL_S)

    # ------------------------------------------------------------ the first run

    def choose_recognition(self, model_id: str) -> None:
        """Settings → Voice: `model_id` becomes the recognition model."""
        view = self.get("/v1/speech/settings")
        assert view.status_code == httpx2.codes.OK, view.text
        fields = (
            "stt_model",
            "stt_engine",
            "stt_gpu_model",
            "tts_model",
            "tts_voice",
            "tts_speed",
            "max_turn_s",
        )
        body = {name: view.json()[name] for name in fields} | {"stt_gpu_model": model_id}
        saved = self.put("/v1/speech/settings", json=body)
        assert saved.status_code == httpx2.codes.OK, saved.text
        assert saved.json()["stt_gpu_model"] == model_id, saved.json()

    def finish_first_run(self) -> None:
        """The first run, as the learner goes through it: base.en q8 for recognition, then
        "On this computer", small tier. Every model is there, so nothing downloads: the setup
        only gives the conversation to the tier."""
        self.choose_recognition(RECOGNITION)
        started = self.post("/v1/setup", json={"chat": "local", "tier": "small"})
        assert started.status_code == httpx2.codes.ACCEPTED, started.text
        deadline = time.monotonic() + SETUP_TIMEOUT_S
        while (state := self.get("/v1/setup").json())["running"]:
            assert time.monotonic() < deadline, f"the setup still runs: {state}"
            time.sleep(POLL_S)
        assert state["ready"], f"not ready after the setup (a model was not found?): {state}"

    # ------------------------------------------------------------ processes

    def engines(self) -> list[ProcessInfo]:
        """The api's engines now, the router's model instances included: every process it
        started but a `--list-devices` run, the hardware report's, which ends before
        `/v1/system` answers."""
        found = [p for p in descendants(self.pid) if "--list-devices" not in p.argv]
        self._seen.update(p.pid for p in found)
        return found

    def engine_pid(self, name: str) -> int | None:
        """The engine `name` (`whisper-server`, `llama-server`) that the api itself started."""
        pids = [p.pid for p in self.engines() if p.name == name and p.parent == self.pid]
        assert len(pids) <= 1, f"more than one {name}: {pids}"
        return pids[0] if pids else None

    @staticmethod
    def is_running(pid: int) -> bool:
        return alive(pid)

    @staticmethod
    def kill_engine(pid: int) -> None:
        """An engine crashes: SIGKILL on Linux, `TerminateProcess` on Windows."""
        kill_process(pid)

    @staticmethod
    def left_after(pids: Iterable[int], seconds: float) -> set[int]:
        """The processes of `pids` still running after `seconds` (or sooner, once none is)."""
        return left_after(pids, seconds)

    def close(self) -> int:
        """The desktop app closes: it closes the api's stdin and waits for its exit."""
        assert self.process.stdin is not None
        self.process.stdin.close()
        return self.process.wait(timeout=API_EXIT_S)

    def kill(self) -> None:
        """A crash of the api: SIGKILL on Linux, `TerminateProcess` on Windows."""
        self.process.kill()

    def stop(self) -> None:
        """Teardown: close it as the app does, kill it if that fails, then whatever it started
        that is still running (a test that failed halfway)."""
        with contextlib.suppress(Exception):
            if self.process.poll() is None:
                self.engines()
        if self.process.poll() is None:
            with contextlib.suppress(subprocess.TimeoutExpired, OSError):
                self.close()
        if self.process.poll() is None:
            self.kill()
            self.process.wait()
        for pid in self._seen:
            if alive(pid):
                kill_process(pid)
        if self.process.stdin is not None:  # killed: its pipe is still ours to close
            with contextlib.suppress(OSError):
                self.process.stdin.close()
        self.http.close()

    # ------------------------------------------------------------ conversations and logs

    @contextlib.contextmanager
    def conversation(self, *, speak: bool = False) -> Iterator[Conversation]:
        """An open conversation (`session.start`, then `session.ready`), as the app opens one:
        no `Origin` (not a browser), the api's loopback name."""
        with connect(
            f"ws://127.0.0.1:{self.port}/ws/session",
            open_timeout=30,
            close_timeout=5,
            max_size=None,
            proxy=None,
        ) as socket:
            talk = Conversation(socket)
            talk.send("session.start", speak=speak)
            talk.wait_for("session.ready")
            yield talk

    def log_files(self) -> list[Path]:
        logs = self.data.logs
        return [
            self.data.console,
            logs / "api.log",
            logs / "router.log",
            logs / "recognition.log",
        ]

    def log_sections(self) -> list[tuple[str, str]]:
        return [(f"{path.name} ({path})", _tail(path)) for path in self.log_files()]

    def log_text(self) -> str:
        return "\n".join(f"--- {title}\n{text}" for title, text in self.log_sections())


@dataclass
class LocalApps:
    """Starts apis in local mode, each on a data folder of its own, and stops them all at
    teardown."""

    tmp_path_factory: pytest.TempPathFactory
    models: AppModels
    started: list[LocalApi] = field(default_factory=list)

    def launch(self, data: DataFolder) -> LocalApi:
        """`python -m vt_api` on `data`, as the desktop app starts it; returns once `/healthz`
        answers."""
        port = _free_port()
        with data.console.open("ab") as console:
            process = subprocess.Popen(
                [sys.executable, "-m", "vt_api"],
                stdin=subprocess.PIPE,
                stdout=console,
                stderr=subprocess.STDOUT,
                cwd=data.root.parent,  # no `.env` there
                env=_api_environment(data, port),
            )
        api = LocalApi(data, port, process)
        self.started.append(api)
        api.wait_until_up()
        return api

    def fresh(self) -> LocalApi:
        """A first launch: every model installed, nothing chosen."""
        return self.launch(_data_folder(self.tmp_path_factory, self.models))

    def ready(self) -> LocalApi:
        """An api after its first run, both engines running (see the section's comment)."""
        first = self.fresh()
        first.finish_first_run()
        returncode = first.close()
        assert returncode == 0, f"the first launch exited with {returncode}:\n{first.log_text()}"
        first.stop()
        self.started.remove(first)
        api = self.launch(first.data)
        api.wait_until_running("router", "recognition")
        return api

    def stop_all(self) -> None:
        for api in reversed(self.started):
            api.stop()


@pytest.fixture(scope="module")
def local_api(
    llama_server: Path,
    whisper_server: Path,
    app_models: AppModels,
    tmp_path_factory: pytest.TempPathFactory,
) -> Iterator[LocalApi]:
    """One api for a module's tests that leave it running: after its first run, both engines
    running."""
    apps = LocalApps(tmp_path_factory, app_models)
    try:
        yield apps.ready()
    finally:
        apps.stop_all()


@pytest.fixture
def local_apps(
    llama_server: Path,
    whisper_server: Path,
    app_models: AppModels,
    tmp_path_factory: pytest.TempPathFactory,
) -> Iterator[LocalApps]:
    """Apis of a test's own, for tests that kill or close them."""
    apps = LocalApps(tmp_path_factory, app_models)
    try:
        yield apps
    finally:
        apps.stop_all()
