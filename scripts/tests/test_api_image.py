"""The api's Docker image (`services/api/Dockerfile`): the Rust `vt-api` and the browser build of
the UI, on Debian's slim image. `just test-image` runs these tests; `uv run pytest` leaves them out.

- `VT_TEST_IMAGE` names an image already built (CI's `voice-tutor-api:ci`). Without it, the session
  first builds `services/api/Dockerfile` from the repository root, as `voice-tutor-api:test`.
- Every test runs its containers with `docker run --rm`, each under a name of its own, and removes
  them with `docker rm --force` however the test ends.
- The api runs attached: its `docker run` is a child process, with the container's output in a log
  file. So the exit code of `docker run` is the api's, and the log outlives `--rm`.
- `/data` is a temporary folder, bind-mounted as `compose.yaml` mounts `./data`, and `chmod 0777`:
  a GitHub runner's uid 1001 owns it, and the container's uid 1000 must write there. What uid 1000
  wrote is deleted at the end from a container as that uid, since the runner's uid may not.
- The private CA is Task 1's throwaway (`services/api/tests/fixtures/tls/`): a server on the host
  presents its certificate for `127.0.0.1` and lists one model, and the api, in a container on the
  host network, lists that provider's models.

Plan: milestone 5, Task 5 ("The api image is built from the Rust binary"), and Review Focus 1 (a
private CA), 4 (upgrading from v0.2, in Docker) and 8 (a zone name in `TZ`, healthy without Python,
and `docker compose stop`).
"""

import http.client
import http.server
import json
import os
import re
import socket
import ssl
import stat
import subprocess
import sys
import threading
import time
import tomllib
import uuid
from collections.abc import Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

pytestmark = pytest.mark.image

REPO = Path(__file__).resolve().parents[2]
DOCKERFILE = REPO / "services/api/Dockerfile"
BUILT = "voice-tutor-api:test"
TLS = REPO / "services/api/tests/fixtures/tls"

# The image's user, and the owner of what it writes in /data.
APP_UID = 1000
# The seconds an api has to answer `/healthz`, and the image to report itself healthy.
STARTUP = 30.0
# `docker stop`'s grace, as `stop_grace_period` in compose.yaml.
GRACE = 20
NOTICES = "/usr/share/doc/voice-tutor/THIRD-PARTY-NOTICES.txt"
INDEX = "/app/ui/index.html"
DATABASE = "voice-tutor.db"
MOVED_ASIDE = "voice-tutor.db.sqlcipher-v0.2"
SQLITE_HEADER = b"SQLite format 3\x00"

# The provider of the private CA's server: its one model, and a key that is obviously not one.
PRIVATE_MODEL = "private-ca-model"
FAKE_KEY = "sk-vt-image-test-not-a-real-key"


# ---------------------------------------------------------------- docker


def _docker(
    *args: str, stdin: bytes | None = None, timeout: float = 120
) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(  # noqa: S603 (docker, with the tests' own arguments)
        ["docker", *args],  # noqa: S607 (the docker on PATH, as `just` finds it)
        input=stdin or b"",
        capture_output=True,
        timeout=timeout,
        check=False,
    )


def _text(output: bytes) -> str:
    return output.decode("utf-8", errors="replace")


def _container_name() -> str:
    return f"vt-image-test-{uuid.uuid4().hex[:12]}"


def _once(
    image: str, *command: str, options: Sequence[str] = (), stdin: bytes | None = None
) -> subprocess.CompletedProcess[bytes]:
    """`command` in a container of its own (`stdin` on its standard input), removed however it
    ends."""
    name = _container_name()
    interactive = ["--interactive"] if stdin is not None else []
    try:
        return _docker(
            "run", "--rm", f"--name={name}", *interactive, *options, image, *command, stdin=stdin
        )
    finally:
        _docker("rm", "--force", name)


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port: int = probe.getsockname()[1]
        return port


@dataclass(frozen=True)
class Answer:
    status: int
    content_type: str
    body: bytes

    def json(self) -> Any:
        return json.loads(self.body)


@dataclass(frozen=True)
class Api:
    """An api container started attached: `process` is its `docker run --rm`, whose output goes to
    `log`. `started` is `time.monotonic()` just before `docker run`."""

    name: str
    port: int
    process: subprocess.Popen[bytes]
    log: Path
    started: float

    def logs(self) -> str:
        return _text(self.log.read_bytes())

    def request(
        self, method: str, path: str, body: object = None, *, timeout: float = 60
    ) -> Answer:
        """`method path` from the host, with `body` as JSON when it is given."""
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        try:
            payload = None if body is None else json.dumps(body).encode()
            headers = {} if body is None else {"Content-Type": "application/json"}
            connection.request(method, path, body=payload, headers=headers)
            response = connection.getresponse()
            return Answer(response.status, response.getheader("Content-Type", ""), response.read())
        finally:
            connection.close()

    def run(self, *command: str) -> subprocess.CompletedProcess[bytes]:
        """`command` in the running container, as its user."""
        return _docker("exec", self.name, *command)


def _wait_until_up(api: Api) -> None:
    """Until `/healthz` answers 200: the database and the key are made before the port opens."""
    deadline = api.started + STARTUP
    while time.monotonic() < deadline:
        if api.process.poll() is not None:
            pytest.fail(
                f"the api exited ({api.process.returncode}) before answering:\n{api.logs()}"
            )
        try:
            if api.request("GET", "/healthz", timeout=2).status == 200:
                return
        except OSError, http.client.HTTPException:
            pass  # not listening yet, or Docker's proxy is there before the api
        time.sleep(0.25)
    pytest.fail(f"the api did not answer /healthz within {STARTUP} s:\n{api.logs()}")


@contextmanager
def _api(
    image: str,
    data: Path,
    log: Path,
    *,
    host_network: bool = False,
    environment: Mapping[str, str] | None = None,
    mounts: Sequence[str] = (),
) -> Iterator[Api]:
    """The image's api, with `data` as its `/data`, once it answers `/healthz`.

    On Docker's network its port 8080 is published on the host's `127.0.0.1`. On the host's
    network it listens on `127.0.0.1` itself (`VT_HOST`, `VT_PORT`). Either way, at a free port.
    """
    name = _container_name()
    port = _free_port()
    if host_network:
        network = ["--network=host", "--env=VT_HOST=127.0.0.1", f"--env=VT_PORT={port}"]
    else:
        network = [f"--publish=127.0.0.1:{port}:8080"]
    variables = [f"--env={key}={value}" for key, value in (environment or {}).items()]
    volumes = [f"--volume={data}:/data", *(f"--volume={mount}" for mount in mounts)]
    command = ["docker", "run", "--rm", f"--name={name}", *network, *variables, *volumes, image]
    with log.open("wb") as output:
        started = time.monotonic()
        process = subprocess.Popen(  # noqa: S603 (docker, with the tests' own arguments)
            command, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT
        )
    api = Api(name=name, port=port, process=process, log=log, started=started)
    try:
        _wait_until_up(api)
        yield api
    finally:
        _docker("rm", "--force", name)
        try:
            process.wait(timeout=60)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def _health(name: str) -> dict[str, Any]:
    """`docker inspect`'s health of the container: `{}` until there is one."""
    shown = _docker("inspect", "--format", "{{json .State.Health}}", name)
    if shown.returncode != 0:
        return {}
    health = json.loads(shown.stdout or b"null")
    return health if isinstance(health, dict) else {}


def _health_within_startup(api: Api) -> dict[str, Any]:
    """The container's health once it is `healthy`, or as it is `STARTUP` s after `docker run`."""
    health = _health(api.name)
    while health.get("Status") != "healthy" and time.monotonic() < api.started + STARTUP:
        time.sleep(0.5)
        health = _health(api.name)
    return health


# ---------------------------------------------------------------- fixtures


@pytest.fixture(scope="session")
def image() -> str:
    """`VT_TEST_IMAGE`, or `services/api/Dockerfile` built as `voice-tutor-api:test`."""
    named = os.environ.get("VT_TEST_IMAGE")
    if named:
        found = _docker("image", "inspect", named)
        if found.returncode != 0:
            pytest.fail(f"VT_TEST_IMAGE={named} is not an image here: {_text(found.stderr)}")
        return named
    # The build's output goes to the test's captured output, shown if it fails.
    built = subprocess.run(  # noqa: S603 (docker, with the tests' own arguments)
        ["docker", "build", "--file", str(DOCKERFILE), "--tag", BUILT, str(REPO)],  # noqa: S607
        stdin=subprocess.DEVNULL,
        check=False,
    )
    if built.returncode != 0:
        pytest.fail(f"docker build -f {DOCKERFILE} failed ({built.returncode}): see its output")
    return BUILT


@pytest.fixture
def data(tmp_path: Path, image: str) -> Iterator[Path]:
    """The folder mounted at `/data`: anyone may write there, as uid 1000 must."""
    folder = tmp_path / "data"
    folder.mkdir()
    folder.chmod(0o777)
    yield folder
    # The api's files are uid 1000's, some only its own: that uid deletes them.
    _once(
        image,
        "find",
        "/data",
        "-mindepth",
        "1",
        "-delete",
        options=[f"--user={APP_UID}:{APP_UID}", f"--volume={folder}:/data"],
    )


@dataclass(frozen=True)
class Provider:
    """A Chat Completions provider over TLS with the private CA's certificate. `requests` holds
    each request it read: its request line and its `Authorization`."""

    base_url: str
    requests: list[tuple[str, str]]


@pytest.fixture
def provider() -> Iterator[Provider]:
    requests: list[tuple[str, str]] = []

    class ModelList(http.server.BaseHTTPRequestHandler):
        """`GET /v1/models`: the one model, as Chat Completions lists them."""

        def do_GET(self) -> None:
            requests.append((self.requestline, self.headers.get("Authorization", "")))
            if self.path != "/v1/models":
                self.send_error(404)
                return
            body = json.dumps(
                {"object": "list", "data": [{"id": PRIVATE_MODEL, "object": "model"}]}
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: Any) -> None:
            """Quiet: the test asserts on `requests`."""

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(TLS / "server.pem", TLS / "server-key.pem")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ModelList)
    # A refused certificate fails the handshake in `accept`, which the server ignores.
    server.socket = context.wrap_socket(server.socket, server_side=True)
    serving = threading.Thread(target=server.serve_forever, daemon=True)
    serving.start()
    try:
        yield Provider(
            base_url=f"https://127.0.0.1:{server.server_address[1]}/v1", requests=requests
        )
    finally:
        server.shutdown()
        server.server_close()
        serving.join()


# ---------------------------------------------------------------- the tests


def test_the_image_answers_healthz_with_the_release_version(
    image: str, data: Path, tmp_path: Path
) -> None:
    version = subprocess.run(  # noqa: S603 (our own script)
        [sys.executable, str(REPO / "scripts/version.py"), "check"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()

    with _api(image, data, tmp_path / "api.log") as api:
        answer = api.request("GET", "/healthz")

    assert answer.status == 200
    assert answer.json() == {"status": "ok", "service": "api", "version": version}


def test_the_image_serves_the_built_ui(image: str, data: Path, tmp_path: Path) -> None:
    """`GET /` is the `index.html` Vite built, whose script it serves too: not the source's, which
    loads `/src/main.tsx`."""
    with _api(image, data, tmp_path / "api.log") as api:
        page = api.request("GET", "/")
        built = api.run("cat", INDEX)
        script = re.search(
            r'<script type="module" crossorigin src="(/assets/[^"]+\.js)"', _text(page.body)
        )
        bundle = api.request("GET", script[1]) if script else None

    assert (page.status, page.content_type.split(";")[0]) == (200, "text/html")
    assert (built.returncode, _text(built.stderr)) == (0, "")
    assert page.body == built.stdout
    assert "<title>voice-tutor</title>" in _text(page.body)
    assert "/src/main.tsx" not in _text(page.body)
    assert script is not None, _text(page.body)
    assert bundle is not None
    assert (bundle.status, bundle.content_type.split(";")[0]) == (200, "text/javascript")


def test_the_image_reports_itself_healthy(image: str, data: Path, tmp_path: Path) -> None:
    """Its `HEALTHCHECK` passes without Python or curl, within 30 s of `docker run`."""
    with _api(image, data, tmp_path / "api.log") as api:
        health = _health_within_startup(api)
        logs = api.logs()

    assert health.get("Status") == "healthy", f"{json.dumps(health, indent=2)}\n{logs}"


def test_the_healthcheck_takes_an_empty_vt_port_as_the_api_does(
    image: str, data: Path, tmp_path: Path
) -> None:
    """A `VT_PORT=` line in `.env` reaches the container empty (compose's `env_file`). The api
    takes an empty variable as unset and listens on its default, 8080: the healthcheck must ask
    that port, not `/dev/tcp/127.0.0.1/`, or the image is never healthy."""
    with _api(image, data, tmp_path / "api.log", environment={"VT_PORT": ""}) as api:
        health = _health_within_startup(api)
        logs = api.logs()

    assert health.get("Status") == "healthy", f"{json.dumps(health, indent=2)}\n{logs}"


def test_the_image_runs_as_uid_1000_and_keeps_its_files_in_data(
    image: str, data: Path, tmp_path: Path
) -> None:
    with _api(image, data, tmp_path / "api.log") as api:
        status = api.run("cat", "/proc/1/status")  # the api's process

    lines = _text(status.stdout).splitlines()
    uids = [line.split()[1:] for line in lines if line.startswith("Uid:")]
    assert uids == [[str(APP_UID)] * 4]  # real, effective, saved and file system
    for name in (DATABASE, "secret.key"):
        file = (data / name).stat()  # the runner's uid may stat what it may not read
        assert stat.S_ISREG(file.st_mode), name
        assert (file.st_uid, stat.S_IMODE(file.st_mode)) == (APP_UID, 0o600), name


def test_a_time_zone_name_is_known(image: str) -> None:
    """The learning folder's note names follow `TZ`: the image carries the zones (`tzdata`)."""
    shown = _once(image, "date", "+%Z", options=["--env=TZ=Europe/Paris"])

    assert (shown.returncode, _text(shown.stderr)) == (0, "")
    assert _text(shown.stdout).strip() in {"CET", "CEST"}


def test_a_v02_database_in_data_is_moved_aside(image: str, data: Path, tmp_path: Path) -> None:
    """v0.2's SQLCipher file is encrypted whole, its header too: it reads as random bytes. Written
    by uid 1000, as v0.2's image wrote it, it is moved aside intact, still that uid's, and a new
    SQLite database takes its name."""
    v02 = os.urandom(64 * 1024)
    assert not v02.startswith(SQLITE_HEADER)
    written = _once(
        image,
        "bash",
        "-c",
        f"cat > /data/{DATABASE}",
        options=[f"--user={APP_UID}:{APP_UID}", f"--volume={data}:/data"],
        stdin=v02,
    )
    assert (written.returncode, _text(written.stderr)) == (0, "")
    owner = (data / DATABASE).stat().st_uid
    assert owner == APP_UID

    with _api(image, data, tmp_path / "api.log") as api:
        # Read in the container: the runner's uid may not read uid 1000's files.
        aside = api.run("cat", f"/data/{MOVED_ASIDE}")
        header = api.run("head", "--bytes=16", f"/data/{DATABASE}")
        logs = api.logs()

    assert (aside.returncode, _text(aside.stderr)) == (0, ""), logs
    assert aside.stdout == v02
    assert (data / MOVED_ASIDE).stat().st_uid == owner
    assert (header.returncode, header.stdout) == (0, SQLITE_HEADER), logs


def test_docker_stop_ends_the_api_cleanly(image: str, data: Path, tmp_path: Path) -> None:
    """`docker compose stop` gives the api 20 s (`stop_grace_period`): it exits 0 within them, its
    shutdown logged to the end."""
    with _api(image, data, tmp_path / "api.log") as api:
        asked = time.monotonic()
        stopped = _docker("stop", "-t", str(GRACE), api.name, timeout=GRACE + 30)
        took = time.monotonic() - asked
        code = api.process.wait(timeout=30)
    logs = api.logs()

    assert (stopped.returncode, _text(stopped.stderr)) == (0, "")
    assert code == 0, logs
    assert took < GRACE, f"stopped in {took:.1f} s:\n{logs}"
    shutdown = logs.find("Application shutdown complete.")
    finished = logs.find("Finished server process [1]")
    assert -1 < shutdown < finished, logs


def test_the_image_carries_no_python(image: str) -> None:
    """The runtime is the binary: bash is there (its healthcheck's `/dev/tcp`), Python is not.
    `command -v` exits 1 when bash finds nothing; 127 would mean no bash."""
    found = _once(image, "bash", "-c", "command -v python3")

    assert (found.returncode, _text(found.stdout), _text(found.stderr)) == (1, "", "")


def test_the_image_carries_its_third_party_notices(image: str) -> None:
    """What `vt-api` links, as `bundle_backend.py --notices-only --no-engines` writes it: crates,
    SQLite's dedication, and no engine, which the image does not ship."""
    shown = _once(image, "cat", NOTICES)

    assert (shown.returncode, _text(shown.stderr)) == (0, "")
    notices = _text(shown.stdout)
    headers = [line for line in notices.splitlines() if line.startswith("=== ")]
    for crate in ("ring", "rustls", "unsafe-libyaml"):
        assert any(header.startswith(f"=== {crate} ") for header in headers), (crate, headers)
    sqlite = [header for header in headers if header.startswith("=== SQLite ")]
    assert len(sqlite) == 1, headers
    start = notices.index(sqlite[0]) + len(sqlite[0])
    end = notices.find("\n=== ", start)
    dedication = notices[start : None if end == -1 else end]
    assert "dedicated to the public domain" in dedication
    assert "The author disclaims copyright to this source code." in dedication
    engines = [header for header in headers if "llama.cpp" in header or "whisper.cpp" in header]
    assert engines == []


def test_a_private_ca_from_ssl_cert_file_is_trusted(
    image: str, data: Path, tmp_path: Path, provider: Provider
) -> None:
    """A Docker host behind a TLS-inspecting proxy, or with a private provider, sets
    `SSL_CERT_FILE`: the api trusts that file's CA, as Python's httpx did, and only then."""
    connection = {"kind": "openai_compatible", "base_url": provider.base_url, "api_key": FAKE_KEY}

    with _api(image, data, tmp_path / "refused.log", host_network=True) as api:
        refused = api.request("POST", "/v1/llm/models", connection)
    reached = list(provider.requests)
    with _api(
        image,
        data,
        tmp_path / "trusted.log",
        host_network=True,
        environment={"SSL_CERT_FILE": "/certs/ca.pem"},
        mounts=[f"{TLS / 'ca.pem'}:/certs/ca.pem:ro"],
    ) as api:
        trusted = api.request("POST", "/v1/llm/models", connection)
        logs = api.logs()

    assert (refused.status, refused.json()) == (
        502,
        {"detail": f"Could not connect to {provider.base_url}."},
    )
    assert reached == []  # the handshake failed: no request was read
    assert (trusted.status, trusted.json()) == (200, {"models": [PRIVATE_MODEL]}), logs
    assert provider.requests == [("GET /v1/models HTTP/1.1", f"Bearer {FAKE_KEY}")]


# ---------------------------------------------------------------- the Dockerfile, read


def test_dependabot_can_read_the_base_images() -> None:
    """Dependabot reads a `FROM`'s image as it is written, and skips one behind an `ARG`: in two
    months it never offered a bump of `ghcr.io/astral-sh/uv:${UV_VERSION}`, while compose.yaml's
    written-out tags get theirs each week. So the runtime's dated Debian, which only Dependabot's
    bumps keep patched, and the build's Rust, which it ignores (`.github/dependabot.yml`) because
    it follows `rust-toolchain.toml`, are written out. No Docker needed."""
    channel = tomllib.loads((REPO / "rust-toolchain.toml").read_text(encoding="utf-8"))[
        "toolchain"
    ]["channel"]
    lines = DOCKERFILE.read_text(encoding="utf-8").splitlines()
    froms = [line for line in lines if line.startswith("FROM ")]

    assert f"FROM --platform=$BUILDPLATFORM rust:{channel}-slim-trixie AS build" in froms, froms
    runtime = [line for line in froms if line.endswith(" AS runtime")]
    assert len(runtime) == 1, froms
    assert re.fullmatch(r"FROM debian:trixie-\d{8}-slim AS runtime", runtime[0]), runtime
