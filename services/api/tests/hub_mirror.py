"""A small Hugging Face Hub on 127.0.0.1, for the download tests and the end-to-end flows.

It answers what `huggingface_hub` 2.2 asks when it downloads over plain HTTP (Xet off):
- `GET /api/models/{org}/{name}` and `GET /api/models/{org}/{name}/revision/{rev}` (`model_info`,
  `repo_info`): `id`, `sha` and `siblings` (`rfilename`, `size`, `blobId`, `lfs`);
- `GET /api/models/{org}/{name}/tree/{rev}` (`list_repo_tree`, which `snapshot_download` uses):
  every file, with `type`, `path`, `size`, `oid` and `lfs`;
- `HEAD` and `GET /{org}/{name}/resolve/{rev}/{file}` (`get_hf_file_metadata`, `http_get`):
  `X-Repo-Commit`, `ETag` and `X-Linked-Etag` (the file's SHA-256, as the Hub gives LFS files),
  `X-Linked-Size`, `Content-Length` and `Accept-Ranges`. A `GET` honours `Range: bytes=N-` (and
  `bytes=N-M`) with a 206 and `Content-Range`, unless the mirror ignores ranges.

With `cdn=True` it behaves as the Hub does for large files: `resolve` answers 302 with the same
headers and a `Location` on a second server (another origin, as a CDN's signed URL is), which
serves `GET /blobs/{sha256}`. `huggingface_hub` follows such a redirect only to download, and
sends no `Authorization` there.

`{rev}` is `main` or the repository's commit. Anything else is a 404 with the `X-Error-Code` the
Hub sends (`RepoNotFound`, `RevisionNotFound`, `EntryNotFound`), so `huggingface_hub` raises its
own errors. Every request is recorded, with its `Range` header and whether it carried an
`Authorization`. `publish()` makes a new commit (the Hub moved on); `chunk_delay_s` slows the
bytes down (a slow network, to stop a download midway).

Point `huggingface_hub` at it with `point_huggingface_hub_at`: `HF_ENDPOINT` for a worker
process, and the constants that `huggingface_hub` read from it at import for this process.

As a script, for the end-to-end flows, it serves a folder whose `<org>/<name>/<file>` are the
files of repository `<org>/<name>`, prints its URL on stdout, and stops when stdin closes:

    uv run python services/api/tests/hub_mirror.py <folder>
"""

import hashlib
import json
import re
import sys
import threading
import time
from collections.abc import Mapping
from contextlib import suppress
from dataclasses import dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import TracebackType
from typing import Self
from urllib.parse import unquote, urlsplit

import huggingface_hub
import pytest
from huggingface_hub import constants

_CHUNK = 64 * 1024
_RANGE = re.compile(r"bytes=(\d+)-(\d*)")
_RESOLVE = re.compile(r"/(?P<repo>[^/]+/[^/]+)/resolve/(?P<rev>[^/]+)/(?P<file>.+)")
_INFO = re.compile(r"/api/models/(?P<repo>[^/]+/[^/]+)(?:/revision/(?P<rev>[^/]+))?")
_TREE = re.compile(r"/api/models/(?P<repo>[^/]+/[^/]+)/tree/(?P<rev>[^/]+)(?:/.*)?")
_BLOB = re.compile(r"/blobs/(?P<sha256>[0-9a-f]{64})")


@dataclass(frozen=True, slots=True)
class HubRequest:
    method: str
    path: str
    """Unquoted, without the query."""
    range: str | None
    """The `Range` header, if any."""
    authorization: bool = False
    """Whether it carried an `Authorization` header."""
    cdn: bool = False
    """Sent to the CDN (`cdn=True`), not to the Hub."""


@dataclass(frozen=True, slots=True)
class _File:
    data: bytes
    sha256: str
    git_oid: str


def _file(data: bytes) -> _File:
    git_oid = hashlib.sha1(b"blob %d\0" % len(data) + data, usedforsecurity=False).hexdigest()
    return _File(data, hashlib.sha256(data).hexdigest(), git_oid)


class HubMirror:
    """Serves `repos` (`{"org/name": {"file": bytes}}`) until closed. Use it as a context
    manager, or call `start()` and `close()`."""

    def __init__(
        self,
        repos: Mapping[str, Mapping[str, bytes]],
        *,
        ignore_range: bool = False,
        cdn: bool = False,
    ) -> None:
        self._lock = threading.Lock()
        self._repos: dict[str, dict[str, _File]] = {}
        self._commits: dict[str, str] = {}
        for repo_id, files in repos.items():
            self.publish(repo_id, files)
        self.ignore_range = ignore_range
        """Answer a `Range` request with the whole file (200), as some CDNs do."""
        self.chunk_delay_s = 0.0
        """A pause after each 64 KiB of a file's bytes."""
        self._with_cdn = cdn
        self._requests: list[HubRequest] = []
        self._servers: list[ThreadingHTTPServer] = []
        self._threads: list[threading.Thread] = []

    @classmethod
    def from_folder(cls, root: Path) -> Self:
        """`<root>/<org>/<name>/<file>` are the files of repository `<org>/<name>`."""
        repos: dict[str, dict[str, bytes]] = {}
        for path in sorted(root.glob("*/*/*")):
            if path.is_file():
                org, name, file = path.relative_to(root).parts
                repos.setdefault(f"{org}/{name}", {})[file] = path.read_bytes()
        return cls(repos)

    @property
    def url(self) -> str:
        if not self._servers:
            raise RuntimeError("The mirror is not running.")
        return f"http://127.0.0.1:{self._servers[0].server_port}"

    @property
    def cdn_url(self) -> str:
        if len(self._servers) < 2:
            raise RuntimeError("The mirror's CDN is not running.")
        return f"http://127.0.0.1:{self._servers[1].server_port}"

    def publish(self, repo_id: str, files: Mapping[str, bytes]) -> str:
        """Replace the repository's files with `files`, as a new commit on the Hub; returns
        that commit."""
        built = {name: _file(data) for name, data in files.items()}
        commit = _commit(repo_id, built)
        with self._lock:
            self._repos[repo_id] = built
            self._commits[repo_id] = commit
        return commit

    def commit(self, repo_id: str) -> str:
        """The repository's current commit: 40 hex digits, as the Hub's."""
        with self._lock:
            return self._commits[repo_id]

    def etag(self, repo_id: str, file: str) -> str:
        """The file's ETag without quotes (its SHA-256): its blob's name in the cache."""
        with self._lock:
            return self._repos[repo_id][file].sha256

    def data(self, repo_id: str, file: str) -> bytes:
        with self._lock:
            return self._repos[repo_id][file].data

    def requests(self) -> list[HubRequest]:
        with self._lock:
            return list(self._requests)

    def downloads(self) -> list[HubRequest]:
        """The `GET` requests that fetch a file's bytes: `/resolve/` on the Hub, or `/blobs/`
        on the CDN with `cdn=True`."""
        return [
            r
            for r in self.requests()
            if r.method == "GET" and (r.cdn if self._with_cdn else "/resolve/" in r.path)
        ]

    def start(self) -> Self:
        self._serve(cdn=False)
        if self._with_cdn:
            self._serve(cdn=True)
        return self

    def close(self) -> None:
        for server in self._servers:
            server.shutdown()
            server.server_close()
        for thread in self._threads:
            thread.join()
        self._servers.clear()
        self._threads.clear()

    def __enter__(self) -> Self:
        return self.start()

    def __exit__(
        self,
        _type: type[BaseException] | None,
        _value: BaseException | None,
        _traceback: TracebackType | None,
    ) -> None:
        self.close()

    def _serve(self, *, cdn: bool) -> None:
        class Handler(_Handler):
            pass

        Handler.mirror = self
        Handler.cdn = cdn
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.daemon_threads = True
        thread = threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
        )
        thread.start()
        self._servers.append(server)
        self._threads.append(thread)

    def _record(self, request: HubRequest) -> None:
        with self._lock:
            self._requests.append(request)

    def _files(self, repo_id: str, rev: str) -> tuple[str, dict[str, _File]] | HTTPStatus:
        with self._lock:
            if repo_id not in self._repos:
                return HTTPStatus.UNAUTHORIZED  # the Hub's answer for a repository it hides
            commit = self._commits[repo_id]
            if rev not in ("main", commit):
                return HTTPStatus.NOT_FOUND
            return commit, self._repos[repo_id]

    def _blob(self, sha256: str) -> _File | None:
        with self._lock:
            return next(
                (f for files in self._repos.values() for f in files.values() if f.sha256 == sha256),
                None,
            )


def _commit(repo_id: str, files: Mapping[str, _File]) -> str:
    listing = repo_id + "".join(f"\n{name} {file.sha256}" for name, file in sorted(files.items()))
    return hashlib.sha1(listing.encode(), usedforsecurity=False).hexdigest()


class _Handler(BaseHTTPRequestHandler):
    mirror: HubMirror
    cdn: bool
    protocol_version = "HTTP/1.0"  # one request per connection: nothing lingers at close()

    def log_message(self, format: str, *args: object) -> None:
        """Quiet: tests read the worker's stderr."""

    def do_HEAD(self) -> None:
        self._answer(body=False)

    def do_GET(self) -> None:
        self._answer(body=True)

    def _answer(self, *, body: bool) -> None:
        path = unquote(urlsplit(self.path).path)
        self.mirror._record(
            HubRequest(
                self.command,
                path,
                self.headers.get("Range"),
                authorization="Authorization" in self.headers,
                cdn=self.cdn,
            )
        )
        if self.cdn:
            match = _BLOB.fullmatch(path)
            blob = self.mirror._blob(match["sha256"]) if match else None
            if blob is not None:
                self._send_file(blob, body=body)
            else:
                self._error(HTTPStatus.NOT_FOUND, "EntryNotFound", "No such blob")
        elif body and (match := _TREE.fullmatch(path)):
            self._tree(match["repo"], match["rev"])
        elif body and (match := _INFO.fullmatch(path)):
            self._info(match["repo"], match["rev"] or "main")
        elif match := _RESOLVE.fullmatch(path):
            self._resolve(match["repo"], match["rev"], match["file"], body=body)
        else:
            self._error(HTTPStatus.NOT_FOUND, "RepoNotFound", "Not found")

    def _info(self, repo_id: str, rev: str) -> None:
        found = self.mirror._files(repo_id, rev)
        if isinstance(found, HTTPStatus):
            self._not_served(found, repo_id)
            return
        commit, files = found
        siblings = [
            {
                "rfilename": name,
                "size": len(file.data),
                "blobId": file.git_oid,
                "lfs": {"size": len(file.data), "sha256": file.sha256, "pointerSize": 134},
            }
            for name, file in files.items()
        ]
        self._json({"id": repo_id, "modelId": repo_id, "sha": commit, "siblings": siblings})

    def _tree(self, repo_id: str, rev: str) -> None:
        found = self.mirror._files(repo_id, rev)
        if isinstance(found, HTTPStatus):
            self._not_served(found, repo_id)
            return
        self._json(
            [
                {
                    "type": "file",
                    "path": name,
                    "size": len(file.data),
                    "oid": file.git_oid,
                    "lfs": {"oid": file.sha256, "size": len(file.data), "pointerSize": 134},
                }
                for name, file in found[1].items()
            ]
        )

    def _resolve(self, repo_id: str, rev: str, name: str, *, body: bool) -> None:
        found = self.mirror._files(repo_id, rev)
        if isinstance(found, HTTPStatus):
            self._not_served(found, repo_id)
            return
        commit, files = found
        if name not in files:
            self._error(HTTPStatus.NOT_FOUND, "EntryNotFound", "Entry not found", commit=commit)
            return
        file = files[name]
        if self.mirror._with_cdn:  # as the Hub does for LFS files: to a signed URL elsewhere
            self.send_response(HTTPStatus.FOUND)
            self._file_headers(file, commit)
            self.send_header("Location", f"{self.mirror.cdn_url}/blobs/{file.sha256}")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self._send_file(file, body=body, commit=commit)

    def _file_headers(self, file: _File, commit: str) -> None:
        self.send_header("X-Repo-Commit", commit)
        self.send_header("ETag", f'"{file.sha256}"')
        self.send_header("X-Linked-Etag", f'"{file.sha256}"')
        self.send_header("X-Linked-Size", str(len(file.data)))

    def _send_file(self, file: _File, *, body: bool, commit: str | None = None) -> None:
        size = len(file.data)
        start, end = 0, size - 1
        status = HTTPStatus.OK
        requested = self.headers.get("Range")
        if body and requested and not self.mirror.ignore_range:
            match = _RANGE.fullmatch(requested.strip())
            if match is None or int(match[1]) >= size:
                self.send_response(HTTPStatus.REQUESTED_RANGE_NOT_SATISFIABLE)
                self.send_header("Content-Range", f"bytes */{size}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            start = int(match[1])
            end = min(int(match[2]), size - 1) if match[2] else size - 1
            status = HTTPStatus.PARTIAL_CONTENT
        self.send_response(status)
        if commit is not None:
            self._file_headers(file, commit)
        else:  # the CDN knows the bytes only
            self.send_header("ETag", f'"{file.sha256}"')
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Type", "application/octet-stream")
        if status == HTTPStatus.PARTIAL_CONTENT:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.send_header("Content-Length", str(end - start + 1 if body else size))
        self.end_headers()
        if body:
            self._send_body(file.data[start : end + 1])

    def _send_body(self, data: bytes) -> None:
        with suppress(BrokenPipeError, ConnectionResetError):  # the client stopped reading
            for offset in range(0, len(data), _CHUNK):
                self.wfile.write(data[offset : offset + _CHUNK])
                self.wfile.flush()
                if self.mirror.chunk_delay_s:
                    time.sleep(self.mirror.chunk_delay_s)

    def _not_served(self, status: HTTPStatus, repo_id: str) -> None:
        if status == HTTPStatus.UNAUTHORIZED:
            self._error(status, "RepoNotFound", f"Repository {repo_id} not found")
        else:
            self._error(status, "RevisionNotFound", f"Invalid rev id for {repo_id}")

    def _json(self, value: object) -> None:
        payload = json.dumps(value).encode()
        self.send_response(HTTPStatus.OK)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _error(
        self, status: HTTPStatus, code: str, message: str, *, commit: str | None = None
    ) -> None:
        payload = json.dumps({"error": message}).encode()
        self.send_response(status)
        self.send_header("X-Error-Code", code)
        # The message may echo the request's path (a repository id): on one line, so that a CR or
        # LF in the path cannot end this header and write others (response splitting).
        self.send_header("X-Error-Message", message.replace("\r", " ").replace("\n", " "))
        if commit is not None:
            self.send_header("X-Repo-Commit", commit)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(payload)


def point_huggingface_hub_at(url: str, monkeypatch: pytest.MonkeyPatch) -> None:
    """Send `huggingface_hub`'s requests to `url`: in a worker process (`HF_ENDPOINT`, read at
    import) and in this one (the constants it computed at import). Online, without the
    developer's token, and with a fresh HTTP client; `huggingface_hub.close_session()` after the
    test closes its connections."""
    huggingface_hub.close_session()
    monkeypatch.setenv("HF_ENDPOINT", url)
    monkeypatch.setenv("HF_HUB_DISABLE_IMPLICIT_TOKEN", "1")
    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    for name in ("HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE", "HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(constants, "ENDPOINT", url)
    monkeypatch.setattr(
        constants, "HUGGINGFACE_CO_URL_TEMPLATE", url + "/{repo_id}/resolve/{revision}/{filename}"
    )
    monkeypatch.setattr(constants, "HF_HUB_OFFLINE", False)
    monkeypatch.setattr(constants, "HF_HUB_DISABLE_IMPLICIT_TOKEN", True)


def main(argv: list[str]) -> int:
    (folder,) = argv
    with HubMirror.from_folder(Path(folder)) as mirror:
        print(mirror.url, flush=True)
        sys.stdin.read()  # until the caller closes it
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
