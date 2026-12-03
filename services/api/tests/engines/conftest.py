"""The real engines: the pinned `llama-server` and `whisper-server`, with small models.

`uv run pytest -m engines services/api/tests/engines` runs them, after `just engines`.

- **The marker.** Every test in this folder gets the `engines` marker, so `just test-py` (which
  deselects `engines`) never runs them.
- **The binaries** come from `VT_TEST_ENGINES_DIR` (default `<repo>/.engines`, which
  `just engines` fills): `llama/llama-server[.exe]` and `whisper/whisper-server[.exe]`.
  - A test whose binary is missing skips, and says which file it looked for.
  - Under CI (`CI` set) it fails instead: a job whose every test skipped would pass.
- **The models** are downloaded once, at pinned revisions, into `VT_TEST_MODELS_DIR` (default
  `~/.cache/voice-tutor-test-models`, a Hugging Face cache): about 450 MB the first time.
  - `ggml-tiny.en-q8_0.bin` for whisper.cpp;
  - Kokoro, `ggml-org/Kokoro-82M-GGUF` (the model and its `mmproj`);
  - SmolLM2 135M Instruct, Q4_K_M (101 MiB), a chat model with a chat template.
- **The models folder** sits under a user name with a space and accents, as in
  `C:\\Users\\José Pérez\\…` (Review Focus 1). The preset and every model path go through it.
- **The engines** run on free `127.0.0.1` ports.
  - The fixtures wait for each engine's health route.
  - They always stop the engine and what it started (the router's model instances), even when
    the start or the test fails.
  - Each engine writes to a log file; a failing test's report ends with the log's last lines.

Both variables are read once, at import: the api tests' `_isolated_env` hides every `VT_*`
variable from the tests themselves.
"""

import contextlib
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import time
from collections.abc import Generator, Iterator, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

import httpx2
import pytest
from huggingface_hub import hf_hub_download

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


WHISPER_MODEL = HubFile(
    "ggerganov/whisper.cpp", "5359861c739e955e79d9a303bcbc70fb988958b1", "ggml-tiny.en-q8_0.bin"
)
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
