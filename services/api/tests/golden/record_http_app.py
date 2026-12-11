"""Record `http_app.json`: what the Python api's FastAPI app answers around its routes, for
`services/api/tests/http_app.rs` and `services/api/tests/contract.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_http_app.py

Every answer comes from `create_app` itself (FastAPI and Starlette as locked), called through
`httpx2.ASGITransport` with the base URL `http://test`, on a container whose learner service is a
fake (B1, native explanations, Spanish; a save answers the saved profile) and whose other
services are never reached. A `Location` that names the app is kept with `{base}` in place of
`http://test`: the Rust tests put their own server's address there.

The sections:
- `health`: `GET /healthz`.
- `routing`: unknown paths, a known path with another method (and its `Allow`), and paths that
  match only without their trailing slash (307, with the query kept), on the default settings.
- `cors`: requests with and without `Origin`, preflights allowed and refused for each reason,
  on the default origins (`default`) and with `VT_CORS_ORIGINS=["*"]` (`any_origin`). The
  headers kept are the ones CORS sets or changes (`HEADERS`); a header missing from a case's
  `headers` was not sent.
- `trusted_hosts`: local mode (`VT_LOCAL_ENGINES_DIR` set, local routes off) with a `Host`
  header each; the refusal comes before CORS and before routing.
- `ui`: `VT_UI_DIR` pointing at a folder holding `UI_FILES` (`ui_files`), with `OUT_OF_REACH_FILE`
  (`ui_out_of_reach_file`) next to the folder, out of reach. API routes win; everything else goes to
  the files, a wrong method on an API path included. The document's answer keeps only its
  top-level keys (`json_keys`).
- `bodies`: raw request bodies (bytes as UTF-8 text, or hex where they are not UTF-8) sent with a
  `Content-Type` (or none) to `PUT /v1/learner` and `POST /v1/llm/providers`, and the answer.
- `internal`: `GET /v1/learner` when the learner service raises: Starlette's bare 500.
- `ui_404_page`: `VT_UI_DIR` pointing at a folder holding `UI_404_FILES`, a `404.html` among
  them, which Starlette serves (status 404) for a path it does not find.
- `ui_links`: symbolic links made in the `ui` folder (name, target) before its cases ran: one
  that leaves the folder, one to a folder outside it, one that stays inside.
- `wide_bodies`: `PUT /v1/learner` with JSON in UTF-16 and UTF-32 (with and without a byte order
  mark), and bodies those encodings cannot decode, in hex (`body_hex`). `json.loads` reads bytes
  in the encoding `json.detect_encoding` finds, with `surrogatepass`.
- `document_head`: the `Content-Length` of `HEAD /openapi.json` and the length of the body
  `GET /openapi.json` answers.

`Allow` is kept with its methods sorted: for a route with GET, Starlette also allows HEAD, and
lists the two in the order of a Python set, which changes from run to run. The LLM service is a
fake that knows no provider (`UnknownProviderError`) for the routes that take a provider id, so
the percent-decoded ids show in its 404s. Bodies too long to keep (`body_spec`) are built: `n`
nested lists (`nested`), or a number of `n` digits with a `sign`.

Nothing here holds a key: the key-like values in `bodies` are structured, not random.
"""

import asyncio
import json
import tempfile
from collections.abc import Mapping
from pathlib import Path
from typing import Any
from unittest.mock import create_autospec

import httpx2

from vt_api.config import Settings
from vt_api.container import Container
from vt_api.domain.llm import UnknownProviderError
from vt_api.main import create_app
from vt_api.services.library import LibraryService
from vt_api.services.llm import LlmService
from vt_api.services.notebook import NotebookService
from vt_api.services.speech import SpeechService
from vt_contracts.learner import LearnerProfile, LearnerProfileView

OUTPUT = Path(__file__).with_name("http_app.json")
BASE = "http://test"

HEADERS = [
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-allow-credentials",
    "access-control-allow-private-network",
    "access-control-expose-headers",
    "access-control-max-age",
    "vary",
    "allow",
    "location",
    "content-type",
]
"""The response headers kept, when sent."""

FAKE_KEY = "fake" * 3 + "3456"  # built, not a literal, as in test_llm_api.py

UI_FILES = {
    "index.html": "<h1>voice-tutor</h1>",
    "assets/app.js": "console.log('voice-tutor');",
    "assets/style.css": "h1 { color: teal; }",
    "sub/index.html": "<h1>sub</h1>",
    "notes.txt": "plain text",
    "assets/app.mjs": "export default 1;",
    "assets/app.js.map": "{}",
    "data.json": "{}",
    "logo.svg": "<svg/>",
    "icon.png": "png",
    "icon.ico": "ico",
    "font.woff2": "woff2",
    "mod.wasm": "wasm",
    "site.webmanifest": "{}",
    "readme.md": "# read me",
    "page.htm": "<p>htm</p>",
    "UPPER.CSS": "p {}",
    "file.unknownext": "?",
    "models/vad.onnx": "onnx",
}
UI_LINKS = {
    "escape.txt": "../secret.txt",
    "outside": "..",
    "alias.html": "index.html",
    "inner": "sub",
}
"""Links made in the UI's folder: (name, target relative to the folder)."""
UI_404_FILES = {
    "index.html": "<h1>voice-tutor</h1>",
    "404.html": "<h1>not here</h1>",
    "empty/keep.txt": "a folder without index.html",
}
OUT_OF_REACH_FILE = "secret.txt"
"""Next to the UI's folder: no URL reaches it."""


class FakeLearner:
    """The learner service: B1, native explanations, Spanish."""

    async def view(self) -> LearnerProfileView:
        return LearnerProfileView(
            level="B1", explanations="native", native_language="es", source="environment"
        )

    async def save(self, profile: LearnerProfile) -> LearnerProfileView:
        return LearnerProfileView(
            level=profile.level,
            explanations=profile.explanations,
            native_language="es",
            source="saved",
        )


class BrokenLearner(FakeLearner):
    async def view(self) -> LearnerProfileView:
        raise RuntimeError("the settings database is closed")


def _unknown(provider_id: str, *_: object) -> None:
    raise UnknownProviderError(provider_id)


def _llm() -> Any:
    """The LLM service: no provider is known."""
    llm = create_autospec(LlmService, instance=True)
    llm.remove_provider.side_effect = _unknown
    llm.provider_models.side_effect = _unknown
    llm.update_provider.side_effect = _unknown
    return llm


def _container(learner: FakeLearner) -> Container:
    return Container(
        llm=_llm(),
        learner=learner,  # type: ignore[arg-type]
        speech=create_autospec(SpeechService, instance=True),
        notebook=create_autospec(NotebookService, instance=True),
        library=create_autospec(LibraryService, instance=True),
    )


def _client(settings: Settings, learner: FakeLearner | None = None) -> httpx2.AsyncClient:
    app = create_app(settings, container=_container(learner or FakeLearner()), local_routes=False)
    transport = httpx2.ASGITransport(app=app, raise_app_exceptions=False)
    return httpx2.AsyncClient(transport=transport, base_url=BASE)


def _kept(headers: httpx2.Headers) -> dict[str, str]:
    kept = {}
    for name in HEADERS:
        values = headers.get_list(name)
        if name == "allow":
            values = sorted(method.strip() for value in values for method in value.split(","))
        if values:
            kept[name] = ", ".join(values).replace(BASE, "{base}")
    return kept


async def _answer(
    client: httpx2.AsyncClient,
    method: str,
    path: str,
    headers: Mapping[str, str] | None = None,
    content: bytes | None = None,
) -> dict[str, Any]:
    response = await client.request(method, path, headers=headers, content=content)
    answer: dict[str, Any] = {"status": response.status_code, "headers": _kept(response.headers)}
    if response.content and response.headers.get("content-type", "").startswith("application/json"):
        answer["json"] = response.json()
    else:
        answer["text"] = response.text
    return answer


# ---------------------------------------------------------------- routing

PROVIDER_UPDATE = json.dumps({"name": "Home", "base_url": "http://home.example/v1"}).encode()
"""A valid body for `PUT /v1/llm/providers/{provider_id}`."""

# (name, method, path)
ROUTING: list[tuple[str, str, str]] = [
    ("an unknown path", "GET", "/nope"),
    ("an unknown path under /v1", "POST", "/v1/nope"),
    ("the root without a UI", "GET", "/"),
    ("POST on a GET route", "POST", "/healthz"),
    ("HEAD on a GET route", "HEAD", "/healthz"),
    ("OPTIONS without a preflight", "OPTIONS", "/healthz"),
    ("PATCH on a GET and PUT route", "PATCH", "/v1/learner"),
    ("DELETE on a GET and PUT route", "DELETE", "/v1/learner"),
    ("GET on a POST route", "GET", "/v1/llm/providers"),
    ("POST on a GET and DELETE route", "POST", "/v1/llm/settings"),
    ("GET on a PUT and DELETE route", "GET", "/v1/llm/providers/p1"),
    ("POST on a GET route with a parameter", "POST", "/v1/llm/providers/p1/models"),
    ("a trailing slash", "GET", "/healthz/"),
    ("two trailing slashes", "GET", "/healthz//"),
    ("a trailing slash and a query", "GET", "/healthz/?a=1&b=%20"),
    ("a trailing slash on a GET and PUT route", "PUT", "/v1/learner/"),
    ("a trailing slash with the wrong method", "GET", "/v1/llm/providers/"),
    ("a trailing slash after a parameter", "DELETE", "/v1/llm/providers/p1/"),
    ("a trailing slash on the document", "GET", "/openapi.json/"),
    ("a trailing slash on an unknown path", "GET", "/nope/"),
    ("HEAD on the document", "HEAD", "/openapi.json"),
    ("POST on the document", "POST", "/openapi.json"),
    ("PUT on the document", "PUT", "/openapi.json"),
    ("DELETE on the document", "DELETE", "/openapi.json"),
    ("PATCH on the document", "PATCH", "/openapi.json"),
    ("OPTIONS on the document", "OPTIONS", "/openapi.json"),
    ("a method HTTP does not define, on the document", "FOO", "/openapi.json"),
    ("a query on a 405", "POST", "/healthz?x=1"),
    ("a letter percent-encoded", "GET", "/h%65althz"),
    ("a trailing slash percent-encoded", "GET", "/healthz%2F"),
    ("a query with UTF-8 on a 307", "GET", "/v1/learner/?q=%C3%A9&r=a%20b"),
    ("two slashes first", "GET", "//healthz"),
    ("an empty parameter", "GET", "/v1/llm/providers//models"),
    ("a percent-encoded slash inside a parameter", "DELETE", "/v1/llm/providers/a%2Fb"),
    ("a percent-encoded slash that makes another route", "GET", "/v1/llm/providers/a%2Fmodels"),
    ("a parameter in UTF-8", "DELETE", "/v1/llm/providers/%C3%A9"),
    ("a parameter that is not UTF-8", "DELETE", "/v1/llm/providers/%FF"),
    ("a parameter with a space", "PUT", "/v1/llm/providers/a%20b"),
    ("a method HTTP does not define", "FOO", "/healthz"),
    ("a method HTTP does not define, on an unknown path", "FOO", "/nope"),
]


async def _routing() -> list[dict[str, Any]]:
    cases = []
    async with _client(Settings(_env_file=None)) as client:
        for name, method, path in ROUTING:
            content = PROVIDER_UPDATE if method == "PUT" and "providers" in path else None
            headers = {"Content-Type": "application/json"} if content else None
            answer = await _answer(client, method, path, headers, content)
            sent: dict[str, Any] = (
                {"request": headers, "request_body": content.decode()} if content else {}
            )
            cases.append({"name": name, "method": method, "path": path, **sent, **answer})
    return cases


# ---------------------------------------------------------------- CORS

TAURI = "tauri://localhost"
EVIL = "https://evil.example"

# (name, method, path, request headers)
CORS_DEFAULT: list[tuple[str, str, str, dict[str, str]]] = [
    ("no origin", "GET", "/healthz", {}),
    ("the desktop app on Linux and macOS", "GET", "/healthz", {"Origin": TAURI}),
    ("the desktop app on Windows", "GET", "/healthz", {"Origin": "http://tauri.localhost"}),
    ("the Vite dev server", "GET", "/healthz", {"Origin": "http://localhost:1420"}),
    ("another origin", "GET", "/healthz", {"Origin": EVIL}),
    ("an origin in capitals", "GET", "/healthz", {"Origin": "TAURI://LOCALHOST"}),
    ("the null origin", "GET", "/healthz", {"Origin": "null"}),
    ("an allowed origin on a 404", "GET", "/nope", {"Origin": TAURI}),
    ("an allowed origin on a 405", "POST", "/healthz", {"Origin": TAURI}),
    ("an allowed origin on a 307", "GET", "/healthz/", {"Origin": TAURI}),
    ("another origin on a 404", "GET", "/nope", {"Origin": EVIL}),
    (
        "OPTIONS with an origin and no requested method",
        "OPTIONS",
        "/healthz",
        {"Origin": TAURI},
    ),
    (
        "a preflight",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI, "Access-Control-Request-Method": "PUT"},
    ),
    (
        "a preflight on an unknown path",
        "OPTIONS",
        "/nope",
        {"Origin": TAURI, "Access-Control-Request-Method": "GET"},
    ),
    (
        "a preflight asking for Content-Type",
        "OPTIONS",
        "/v1/llm/providers",
        {
            "Origin": "http://tauri.localhost",
            "Access-Control-Request-Method": "POST",
            "Access-Control-Request-Headers": "content-type",
        },
    ),
    (
        "a preflight asking for safelisted headers, spaced and in capitals",
        "OPTIONS",
        "/v1/llm/providers",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "POST",
            "Access-Control-Request-Headers": "Content-Type, ACCEPT ,accept-language",
        },
    ),
    (
        "a preflight for each allowed method: DELETE",
        "OPTIONS",
        "/v1/llm/settings",
        {"Origin": TAURI, "Access-Control-Request-Method": "DELETE"},
    ),
    (
        "a preflight for PATCH, which no route serves",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI, "Access-Control-Request-Method": "PATCH"},
    ),
    (
        "a preflight from another origin",
        "OPTIONS",
        "/v1/learner",
        {"Origin": EVIL, "Access-Control-Request-Method": "PUT"},
    ),
    (
        "a preflight for a method not allowed",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI, "Access-Control-Request-Method": "TRACE"},
    ),
    (
        "a preflight for HEAD",
        "OPTIONS",
        "/healthz",
        {"Origin": TAURI, "Access-Control-Request-Method": "HEAD"},
    ),
    (
        "a preflight for a method in lower case",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI, "Access-Control-Request-Method": "put"},
    ),
    (
        "a preflight for a header not allowed",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "PUT",
            "Access-Control-Request-Headers": "content-type, x-api-key",
        },
    ),
    (
        "a preflight for an empty header list",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "PUT",
            "Access-Control-Request-Headers": "",
        },
    ),
    (
        "a preflight for the private network",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "PUT",
            "Access-Control-Request-Private-Network": "true",
        },
    ),
    (
        "a preflight refused for every reason",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": EVIL,
            "Access-Control-Request-Method": "TRACE",
            "Access-Control-Request-Headers": "authorization",
            "Access-Control-Request-Private-Network": "true",
        },
    ),
]

CORS_DEFAULT += [
    (
        "a preflight for an empty method",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI, "Access-Control-Request-Method": ""},
    ),
    (
        "a preflight for a header list with an empty name",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "PUT",
            "Access-Control-Request-Headers": "content-type,,accept",
        },
    ),
    (
        "a preflight from an origin with a trailing slash",
        "OPTIONS",
        "/v1/learner",
        {"Origin": TAURI + "/", "Access-Control-Request-Method": "PUT"},
    ),
    (
        "a preflight from the null origin",
        "OPTIONS",
        "/v1/learner",
        {"Origin": "null", "Access-Control-Request-Method": "PUT"},
    ),
    (
        "a preflight saying no to the private network",
        "OPTIONS",
        "/v1/learner",
        {
            "Origin": TAURI,
            "Access-Control-Request-Method": "PUT",
            "Access-Control-Request-Private-Network": "false",
        },
    ),
    (
        "a preflight without an origin",
        "OPTIONS",
        "/v1/learner",
        {"Access-Control-Request-Method": "PUT"},
    ),
    ("an allowed origin on a 422", "PUT", "/v1/learner", {"Origin": TAURI}),
]

CORS_ANY_ORIGIN: list[tuple[str, str, str, dict[str, str]]] = [
    ("no origin", "GET", "/healthz", {}),
    ("any origin", "GET", "/healthz", {"Origin": EVIL}),
    (
        "a preflight from any origin",
        "OPTIONS",
        "/v1/learner",
        {"Origin": EVIL, "Access-Control-Request-Method": "PUT"},
    ),
    (
        "a preflight for a method not allowed",
        "OPTIONS",
        "/v1/learner",
        {"Origin": EVIL, "Access-Control-Request-Method": "TRACE"},
    ),
]


async def _cors(
    settings: Settings, cases: list[tuple[str, str, str, dict[str, str]]]
) -> list[dict[str, Any]]:
    answers = []
    async with _client(settings) as client:
        for name, method, path, headers in cases:
            answer = await _answer(client, method, path, headers)
            answers.append(
                {"name": name, "method": method, "path": path, "request": headers, **answer}
            )
    return answers


# ---------------------------------------------------------------- trusted hosts

# (name, method, path, request headers): `Host` is always one of them.
TRUSTED_HOSTS: list[tuple[str, str, str, dict[str, str]]] = [
    ("127.0.0.1 with a port", "GET", "/healthz", {"Host": "127.0.0.1:8080"}),
    ("127.0.0.1 without a port", "GET", "/healthz", {"Host": "127.0.0.1"}),
    ("localhost with a port", "GET", "/healthz", {"Host": "localhost:1420"}),
    ("localhost in capitals", "GET", "/healthz", {"Host": "LocalHost:8080"}),
    ("another name", "GET", "/healthz", {"Host": "evil.example"}),
    ("another name with a port", "GET", "/healthz", {"Host": "evil.example:8080"}),
    ("a name that resolves to 127.0.0.1", "GET", "/healthz", {"Host": "127.0.0.1.nip.io"}),
    ("a name that starts with localhost", "GET", "/healthz", {"Host": "localhost.evil.example"}),
    ("another loopback address", "GET", "/healthz", {"Host": "127.0.0.2:8080"}),
    ("the IPv6 loopback", "GET", "/healthz", {"Host": "[::1]:8080"}),
    ("an empty Host", "GET", "/healthz", {"Host": ""}),
    ("another name on an unknown path", "GET", "/nope", {"Host": "evil.example"}),
    ("another name on a route that changes things", "PUT", "/v1/learner", {"Host": "evil.example"}),
    (
        "another name on a preflight from the desktop app",
        "OPTIONS",
        "/v1/learner",
        {"Host": "evil.example", "Origin": TAURI, "Access-Control-Request-Method": "PUT"},
    ),
    ("localhost in capitals without a port", "GET", "/healthz", {"Host": "LOCALHOST"}),
    ("localhost with a trailing dot", "GET", "/healthz", {"Host": "localhost."}),
    ("a port with leading zeros", "GET", "/healthz", {"Host": "localhost:0080"}),
    ("a port out of range", "GET", "/healthz", {"Host": "127.0.0.1:99999"}),
    ("an empty port", "GET", "/healthz", {"Host": "localhost:"}),
    ("two ports", "GET", "/healthz", {"Host": "localhost:8080:1"}),
    ("a port that is not digits", "GET", "/healthz", {"Host": "localhost:http"}),
    ("the IPv6 loopback without a port", "GET", "/healthz", {"Host": "[::1]"}),
    ("a user before the name", "GET", "/healthz", {"Host": "user@localhost"}),
    ("a percent-encoded name", "GET", "/healthz", {"Host": "%6cocalhost"}),
    ("a short form of 127.0.0.1", "GET", "/healthz", {"Host": "127.1"}),
    ("the unspecified address", "GET", "/healthz", {"Host": "0.0.0.0:8080"}),
    (
        "localhost on a preflight from the desktop app",
        "OPTIONS",
        "/v1/learner",
        {"Host": "localhost:8080", "Origin": TAURI, "Access-Control-Request-Method": "PUT"},
    ),
]


async def _trusted_hosts(engines: Path) -> list[dict[str, Any]]:
    settings = Settings(_env_file=None, local_engines_dir=engines)
    answers = []
    async with _client(settings) as client:
        for name, method, path, headers in TRUSTED_HOSTS:
            answer = await _answer(client, method, path, headers)
            answers.append(
                {"name": name, "method": method, "path": path, "request": headers, **answer}
            )
    return answers


# ---------------------------------------------------------------- the UI

# (name, method, path)
UI: list[tuple[str, str, str]] = [
    ("the root", "GET", "/"),
    ("index.html by name", "GET", "/index.html"),
    ("a script", "GET", "/assets/app.js"),
    ("a stylesheet", "GET", "/assets/style.css"),
    ("a text file", "GET", "/notes.txt"),
    ("a folder without its slash", "GET", "/sub"),
    ("a folder", "GET", "/sub/"),
    ("a folder without index.html", "GET", "/assets/"),
    ("a missing file", "GET", "/missing.js"),
    ("a path that escapes the folder", "GET", "/..%2fsecret.txt"),
    ("POST on the root", "POST", "/"),
    ("the API first", "GET", "/healthz"),
    ("the document first", "GET", "/openapi.json"),
    ("an API route that changes things", "PUT", "/v1/learner"),
    ("an API path with a trailing slash", "GET", "/healthz/"),
    ("an API path with another method: GET", "GET", "/v1/llm/providers"),
    ("an API path with another method: POST", "POST", "/healthz"),
    ("HEAD on a file", "HEAD", "/index.html"),
    ("HEAD on a missing file", "HEAD", "/missing.js"),
    ("OPTIONS on a file", "OPTIONS", "/index.html"),
    ("PUT on a file", "PUT", "/index.html"),
    ("a folder without its slash, with a query", "GET", "/sub?a=1&b=%C3%A9"),
    ("a NUL in the path", "GET", "/%00"),
    ("a link that leaves the folder", "GET", "/escape.txt"),
    ("a file through a linked folder outside", "GET", "/outside/secret.txt"),
    ("a link inside the folder", "GET", "/alias.html"),
    ("a linked folder inside", "GET", "/inner/"),
    ("HEAD on the document", "HEAD", "/openapi.json"),
    ("HEAD on an API GET path", "HEAD", "/healthz"),
    ("a percent-encoded file name", "GET", "/n%6ftes.txt"),
    ("a parent segment inside", "GET", "/assets/..%2fnotes.txt"),
    ("a module script", "GET", "/assets/app.mjs"),
    ("a source map", "GET", "/assets/app.js.map"),
    ("JSON", "GET", "/data.json"),
    ("SVG", "GET", "/logo.svg"),
    ("PNG", "GET", "/icon.png"),
    ("an icon", "GET", "/icon.ico"),
    ("a font", "GET", "/font.woff2"),
    ("WebAssembly", "GET", "/mod.wasm"),
    ("a web manifest", "GET", "/site.webmanifest"),
    ("Markdown", "GET", "/readme.md"),
    ("an .htm page", "GET", "/page.htm"),
    ("an extension in capitals", "GET", "/UPPER.CSS"),
    ("an unknown extension", "GET", "/file.unknownext"),
    ("an ONNX model, as the UI's build ships one", "GET", "/models/vad.onnx"),
]

UI_404: list[tuple[str, str, str]] = [
    ("a missing file", "GET", "/missing"),
    ("a folder without index.html", "GET", "/empty/"),
    ("a folder without index.html nor its slash", "GET", "/empty"),
    ("a path that escapes the folder", "GET", "/..%2fsecret.txt"),
    ("a NUL in the path", "GET", "/%00"),
    ("HEAD on a missing file", "HEAD", "/missing"),
    ("POST on a missing file", "POST", "/missing"),
    ("the root", "GET", "/"),
    ("the API first", "GET", "/healthz"),
]


async def _ui(parent: Path) -> list[dict[str, Any]]:
    """The files in `parent/ui`, and `parent/secret.txt` next to the folder, out of reach."""
    (parent / OUT_OF_REACH_FILE).write_text("not for the browser")
    folder = parent / "ui"
    _write(folder, UI_FILES)
    for name, target in UI_LINKS.items():
        (folder / name).symlink_to(target)
    return await _ui_cases(folder, UI)


def _write(folder: Path, files: Mapping[str, str]) -> None:
    for name, text in files.items():
        (folder / name).parent.mkdir(parents=True, exist_ok=True)
        (folder / name).write_text(text)


async def _ui_cases(folder: Path, cases: list[tuple[str, str, str]]) -> list[dict[str, Any]]:
    answers = []
    profile = json.dumps({"level": "C1", "explanations": "english"}).encode()
    async with _client(Settings(_env_file=None, ui_dir=folder)) as client:
        for name, method, path in cases:
            content = profile if method == "PUT" else None
            headers = {"Content-Type": "application/json"} if content else None
            answer = await _answer(client, method, path, headers, content)
            if path == "/openapi.json" and "json" in answer:  # its top-level keys are enough
                answer["json_keys"] = sorted(answer.pop("json"))
            answers.append({"name": name, "method": method, "path": path, **answer})
    return answers


async def _ui_404_page(parent: Path) -> list[dict[str, Any]]:
    """The files of `UI_404_FILES` in `parent/ui`, the file out of reach next to it."""
    (parent / OUT_OF_REACH_FILE).write_text("not for the browser")
    folder = parent / "ui"
    _write(folder, UI_404_FILES)
    return await _ui_cases(folder, UI_404)


# ---------------------------------------------------------------- request bodies

LEARNER = "/v1/learner"
PROVIDERS = "/v1/llm/providers"
MODELS = "/v1/llm/models"
TASK = "/v1/llm/tasks/corrections"
S = "\\ud800"
"""A lone surrogate, escaped in JSON."""
JSON = "application/json"
C1 = '{"level": "C1", "explanations": "english"}'

# (name, method, path, Content-Type or None, body)
BODIES: list[tuple[str, str, str, str | None, bytes]] = [
    ("truncated JSON", "PUT", LEARNER, JSON, b'{"level": '),
    ("a trailing comma", "PUT", LEARNER, JSON, b'{"level": "C1", "explanations": "english",}'),
    ("single quotes", "PUT", LEARNER, JSON, b"{'level': 'C1'}"),
    ("a bare word", "PUT", LEARNER, JSON, b"nope"),
    ("a missing comma", "PUT", LEARNER, JSON, b'{"level": "C1" "explanations": "english"}'),
    (
        "accents before the error",
        "PUT",
        LEARNER,
        JSON,
        '{"level": "Straße — ñandú 🦙" "explanations"}'.encode(),
    ),
    (
        "an error on the third line",
        "PUT",
        LEARNER,
        JSON,
        b'{\n  "level": "C1",\n  "explanations": \n}',
    ),
    ("data after the object", "PUT", LEARNER, JSON, (C1 + " x").encode()),
    ("two objects", "PUT", LEARNER, JSON, (C1 + C1).encode()),
    ("an unterminated string", "PUT", LEARNER, JSON, b'{"level": "C1'),
    ("a control character in a string", "PUT", LEARNER, JSON, b'{"level": "C\x011"}'),
    ("a bad escape", "PUT", LEARNER, JSON, b'{"level": "\\q"}'),
    ("only spaces", "PUT", LEARNER, JSON, b"   "),
    ("an empty body", "PUT", LEARNER, JSON, b""),
    ("an empty body without a Content-Type", "PUT", LEARNER, None, b""),
    ("null", "PUT", LEARNER, JSON, b"null"),
    ("a list", "PUT", LEARNER, JSON, b'["C1", "english"]'),
    ("a string", "PUT", LEARNER, JSON, b'"C1"'),
    ("a number", "PUT", LEARNER, JSON, b"42"),
    ("true", "PUT", LEARNER, JSON, b"true"),
    ("an empty object", "PUT", LEARNER, JSON, b"{}"),
    (
        "a duplicate key: the last one counts",
        "PUT",
        LEARNER,
        JSON,
        (C1[:-1] + ', "level": "A2"}').encode(),
    ),
    ("JSON without a Content-Type", "PUT", LEARNER, None, C1.encode()),
    ("broken JSON without a Content-Type", "PUT", LEARNER, None, b'{"level": '),
    ("JSON with a charset", "PUT", LEARNER, "application/json; charset=utf-8", C1.encode()),
    ("JSON in capitals", "PUT", LEARNER, "APPLICATION/JSON", C1.encode()),
    ("a +json type", "PUT", LEARNER, "application/vnd.api+json", C1.encode()),
    ("JSON sent as text", "PUT", LEARNER, "text/plain", C1.encode()),
    ("JSON sent as a form", "PUT", LEARNER, "application/x-www-form-urlencoded", C1.encode()),
    ("JSON sent as another application type", "PUT", LEARNER, "application/xml", C1.encode()),
    ("a Content-Type that is not one", "PUT", LEARNER, "json", C1.encode()),
    ("bytes that are not UTF-8", "PUT", LEARNER, JSON, b'{"level": "\xff"}'),
    (
        "a provider: truncated with its key",
        "POST",
        PROVIDERS,
        JSON,
        f'{{"name": "x", "kind": "openai", "api_key": "{FAKE_KEY}"'.encode(),
    ),
    (
        "a provider: a missing comma after its key",
        "POST",
        PROVIDERS,
        JSON,
        f'{{"api_key": "{FAKE_KEY}" "name": "x"}}'.encode(),
    ),
    ("a provider: no body", "POST", PROVIDERS, None, b""),
    ("a provider: a list with its key", "POST", PROVIDERS, JSON, f'["{FAKE_KEY}"]'.encode()),
    ("a provider: its key as text", "POST", PROVIDERS, "text/plain", f'"{FAKE_KEY}"'.encode()),
    ("an open list", "PUT", LEARNER, JSON, b"["),
    ("an open object", "PUT", LEARNER, JSON, b"{"),
    ("a trailing comma in a list", "PUT", LEARNER, JSON, b"[1,]"),
    ("a missing colon", "PUT", LEARNER, JSON, b'{"level"}'),
    ("a missing value", "PUT", LEARNER, JSON, b'{"level":}'),
    ("a missing comma in a list", "PUT", LEARNER, JSON, b"[1 2]"),
    ("a list left open after a value", "PUT", LEARNER, JSON, b"[1,2"),
    ("a key that is not a string", "PUT", LEARNER, JSON, b"{level: 1}"),
    ("an empty key and a comma", "PUT", LEARNER, JSON, b"{,}"),
    ("a word cut short", "PUT", LEARNER, JSON, b"tru"),
    ("null cut short", "PUT", LEARNER, JSON, b"nul"),
    ("a minus sign alone", "PUT", LEARNER, JSON, b"-"),
    ("a leading zero", "PUT", LEARNER, JSON, b"01"),
    ("a number ending in a dot", "PUT", LEARNER, JSON, b"1."),
    ("an exponent without digits", "PUT", LEARNER, JSON, b"1e"),
    ("a short \\u escape", "PUT", LEARNER, JSON, b'"\\u12"'),
    ("a raw newline in a string", "PUT", LEARNER, JSON, b'"a\nb"'),
    ("accents, then a bare word in a list", "PUT", LEARNER, JSON, '["é", "ñ", x]'.encode()),
    ("a comment", "PUT", LEARNER, JSON, b"// a comment\n{}"),
    ("whitespace of every kind only", "PUT", LEARNER, JSON, b" \t\r\n"),
    ("NaN for a level", "PUT", LEARNER, JSON, b'{"level": NaN, "explanations": "native"}'),
    (
        "Infinity for a level",
        "PUT",
        LEARNER,
        JSON,
        b'{"level": Infinity, "explanations": "native"}',
    ),
    (
        "-Infinity for a level",
        "PUT",
        LEARNER,
        JSON,
        b'{"level": -Infinity, "explanations": "native"}',
    ),
    ("-NaN", "PUT", LEARNER, JSON, b'{"level": -NaN}'),
    ("a number too large for a float", "PUT", LEARNER, JSON, b"1e400"),
    (
        "a lone surrogate escaped",
        "PUT",
        LEARNER,
        JSON,
        b'{"level": "\\ud800", "explanations": "native"}',
    ),
    (
        "a surrogate pair escaped",
        "PUT",
        LEARNER,
        JSON,
        b'{"level": "\\ud83e\\udd99", "explanations": "native"}',
    ),
    ("a UTF-8 byte order mark", "PUT", LEARNER, JSON, b"\xef\xbb\xbf" + C1.encode()),
    ("a UTF-8 byte order mark alone", "PUT", LEARNER, JSON, b"\xef\xbb\xbf"),
    ("a byte order mark, then broken JSON", "PUT", LEARNER, JSON, b'\xef\xbb\xbf{"level": '),
    *[
        (f"a lone surrogate escaped in {where}", method, path, JSON, body.replace("@", S).encode())
        for where, method, path, body in [
            (
                "a provider's name",
                "POST",
                PROVIDERS,
                '{"name": "@", "kind": "openai", "base_url": "http://x.example"}',
            ),
            (
                "a provider's kind",
                "POST",
                PROVIDERS,
                '{"name": "x", "kind": "@", "base_url": "http://x.example"}',
            ),
            (
                "a provider's URL",
                "POST",
                PROVIDERS,
                '{"name": "x", "kind": "openai", "base_url": "http://x.example/@"}',
            ),
            (
                "a provider's key",
                "POST",
                PROVIDERS,
                '{"name": "x", "kind": "openai", "base_url": "http://x.example", "api_key": "a@"}',
            ),
            (
                "a field that does not exist",
                "POST",
                PROVIDERS,
                '{"name": "x", "kind": "openai", "base_url": "http://x.example", "extra": "@"}',
            ),
            (
                "a field's name",
                "POST",
                PROVIDERS,
                '{"name": "x", "kind": "openai", "base_url": "http://x.example", "@": 1}',
            ),
            (
                "every field",
                "POST",
                PROVIDERS,
                '{"name": "@", "kind": "@", "base_url": "@", "api_key": "@"}',
            ),
            (
                "an update's name",
                "PUT",
                f"{PROVIDERS}/p1",
                '{"name": "@", "base_url": "http://x.example"}',
            ),
            (
                "a connection's provider id",
                "POST",
                MODELS,
                '{"kind": "openai", "base_url": "http://x.example", "provider_id": "@"}',
            ),
            ("a task's provider id", "PUT", TASK, '{"provider_id": "@", "model": "m"}'),
            ("a task's model", "PUT", TASK, '{"provider_id": "p1", "model": "m@"}'),
            ("a task's same_as_conversation", "PUT", TASK, '{"same_as_conversation": "@"}'),
            ("a test's provider id", "POST", "/v1/llm/test", '{"provider_id": "@", "model": "m"}'),
            ("a list for a level", "PUT", LEARNER, '{"level": ["@"], "explanations": "native"}'),
            ("a string for a body", "PUT", LEARNER, '"@"'),
        ]
    ],
]

# (name, spec): bodies built from their spec (`body_spec`), too long to keep.
BODY_SPECS: list[tuple[str, dict[str, Any]]] = [
    ("lists nested 1000 deep", {"nested": 1000}),
    ("lists nested 100000 deep", {"nested": 100000}),
    ("a number of 4300 digits", {"digits": 4300, "sign": ""}),
    ("a number of 4301 digits", {"digits": 4301, "sign": ""}),
    ("a negative number of 4300 digits", {"digits": 4300, "sign": "-"}),
    ("a negative number of 4301 digits", {"digits": 4301, "sign": "-"}),
]


def _built(spec: dict[str, Any]) -> bytes:
    if "nested" in spec:
        depth = int(spec["nested"])
        return ("[" * depth + "]" * depth).encode()
    return (str(spec["sign"]) + "1" * int(spec["digits"])).encode()


def _body_text(body: bytes) -> dict[str, str]:
    try:
        return {"body": body.decode()}
    except UnicodeDecodeError:
        return {"body_hex": body.hex()}


async def _bodies() -> list[dict[str, Any]]:
    answers = []
    async with _client(Settings(_env_file=None)) as client:
        for name, method, path, content_type, body in BODIES:
            headers = {"Content-Type": content_type} if content_type is not None else {}
            answer = await _answer(client, method, path, headers, body)
            answers.append(
                {
                    "name": name,
                    "method": method,
                    "path": path,
                    "content_type": content_type,
                    **_body_text(body),
                    **answer,
                }
            )
        for name, spec in BODY_SPECS:
            headers = {"Content-Type": JSON}
            answer = await _answer(client, "PUT", LEARNER, headers, _built(spec))
            answers.append(
                {
                    "name": name,
                    "method": "PUT",
                    "path": LEARNER,
                    "content_type": JSON,
                    "body_spec": spec,
                    **answer,
                }
            )
    return answers


# ---------------------------------------------------------------- the rest


# ---------------------------------------------------------------- UTF-16 and UTF-32


def _raw_surrogate(encoding: str) -> bytes:
    """`{"level": "<U+D800>", "explanations": "native"}` with the surrogate encoded raw."""
    head = '{"level": "'.encode(encoding)
    tail = '", "explanations": "native"}'.encode(encoding)
    return head + "\ud800".encode(encoding, "surrogatepass") + tail


WIDE_BODIES: list[tuple[str, bytes]] = [
    ("UTF-16 with its mark", C1.encode("utf-16")),
    ("UTF-16LE", C1.encode("utf-16-le")),
    ("UTF-16BE", C1.encode("utf-16-be")),
    ("UTF-32 with its mark", C1.encode("utf-32")),
    ("UTF-32LE", C1.encode("utf-32-le")),
    ("UTF-32BE", C1.encode("utf-32-be")),
    ("UTF-16 with its mark, cut to an odd length", C1.encode("utf-16")[:-1]),
    ("UTF-16LE, cut to an odd length", C1.encode("utf-16-le")[:-1]),
    ("a lone surrogate raw in UTF-16LE", _raw_surrogate("utf-16-le")),
    ("a lone surrogate raw in UTF-8", _raw_surrogate("utf-8")),
    (
        "a UTF-32 unit past U+10FFFF",
        '{"level'.encode("utf-32-le")
        + (0x110000).to_bytes(4, "little")
        + '": 1}'.encode("utf-32-le"),
    ),
    ("UTF-16 with its mark, broken JSON", '{"level": '.encode("utf-16")),
]


async def _wide_bodies() -> list[dict[str, Any]]:
    answers = []
    async with _client(Settings(_env_file=None)) as client:
        for name, body in WIDE_BODIES:
            answer = await _answer(client, "PUT", LEARNER, {"Content-Type": JSON}, body)
            answers.append({"name": name, "body_hex": body.hex(), **answer})
    return answers


async def _document_head() -> dict[str, int]:
    async with _client(Settings(_env_file=None)) as client:
        head = await client.head("/openapi.json")
        whole = await client.get("/openapi.json")
    return {
        "head_content_length": int(head.headers["content-length"]),
        "head_body_length": len(head.content),
        "get_length": len(whole.content),
    }


async def _health() -> dict[str, Any]:
    async with _client(Settings(_env_file=None)) as client:
        return await _answer(client, "GET", "/healthz")


async def _internal() -> list[dict[str, Any]]:
    answers = []
    async with _client(Settings(_env_file=None), BrokenLearner()) as client:
        for name, headers in [("no origin", {}), ("an allowed origin", {"Origin": TAURI})]:
            answer = await _answer(client, "GET", LEARNER, headers)
            answers.append({"name": name, "request": headers, **answer})
    return answers


async def _record() -> dict[str, Any]:
    with (
        tempfile.TemporaryDirectory() as engines,
        tempfile.TemporaryDirectory() as ui,
        tempfile.TemporaryDirectory() as ui_404,
    ):
        return {
            "health": await _health(),
            "routing": await _routing(),
            "cors": {
                "default": await _cors(Settings(_env_file=None), CORS_DEFAULT),
                "any_origin": await _cors(
                    Settings(_env_file=None, cors_origins=("*",)), CORS_ANY_ORIGIN
                ),
            },
            "trusted_hosts": await _trusted_hosts(Path(engines)),
            "ui_files": UI_FILES,
            "ui_out_of_reach_file": OUT_OF_REACH_FILE,
            "ui_links": UI_LINKS,
            "ui": await _ui(Path(ui)),
            "ui_404_files": UI_404_FILES,
            "ui_404_page": await _ui_404_page(Path(ui_404)),
            "bodies": await _bodies(),
            "internal": await _internal(),
            "wide_bodies": await _wide_bodies(),
            "document_head": await _document_head(),
        }


def main() -> None:
    golden = asyncio.run(_record())
    OUTPUT.write_text(json.dumps(golden, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
