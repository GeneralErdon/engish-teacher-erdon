"""Record `model_files.json`: how `huggingface_hub` 2.2.0 and the Python api's model files
(`vt_api.adapters.model_download`, `vt_api.adapters.model_files`) lay out and read a Hugging Face
cache folder, for `services/api/tests/model_files.rs`.

Run from the repository root, then commit both files:

    uv run python services/api/tests/golden/record_model_files.py

Nothing here reaches huggingface.co: the downloads come from the local Hub of
`tests/hub_mirror.py`, on 127.0.0.1, with no token.

The sections:
- `huggingface_hub`: the version recorded.
- `hub`: the repositories the local Hub serves. Per repository its commit, and per file its
  bytes (hex), its SHA-256 (the ETag and `X-Linked-Etag` the Hub sends for an LFS file) and its
  size.
- `downloads`: models downloaded into an empty folder, each as the Python api did it:
  - `resumable`: the worker's resumable path (`model_download.main([id, folder, "--resume"])`),
    which the Rust downloader replaces in both modes; or `snapshot_download` (Docker's worker,
    `model_download.main([id, folder])`);
  - `symlinks`: `false` lays the folder out as on Windows without developer mode, where
    `huggingface_hub` moves each new blob into the snapshot instead of linking it.

  For each: the folder's `tree`, what `scan_cache_dir` reads in it (`scan`), and what
  `HfModelFiles` answers about it (`answers`).
- `layouts`: folders built as `tests/unit/test_model_files.py` builds them (revisions, links,
  dangling links, markers, unfinished blobs, copies, a `refs/main` with a newline), and the same
  `scan` and `answers`.

A `tree` is every entry under the folder, sorted by its POSIX path: `dir`; `file`, with its size,
its SHA-256, and its `text` when it is short printable ASCII; `symlink`, with its target as
written. A file without `text` holds the bytes of the hub file with that SHA-256.

`scan` is `_scan_cached_repo` (what `scan_cache_dir` runs on each folder) for each folder of the
cache: the repository, its refs, and per revision its files (name, POSIX path and blob path
relative to the cache, size); or `corrupted` with the exception's class, for a folder
`scan_cache_dir` would only warn about.

`answers` asks `HfModelFiles(folder, single_file_repos={whisper.cpp's repository})` about the
`ids` listed at the top: `present(ids)` and `incomplete()` (sorted), and `snapshot_path(id)` and
`snapshot_dir(id)` for each. The recorder checks that building it changed nothing in the folder
(nothing in a fresh folder is stale), and that every path it answers for a folder `scan` reads
whole is one `scan` lists.
"""

import asyncio
import hashlib
import json
import os
import shutil
import sys
import tempfile
from collections.abc import Callable, Sequence
from importlib.metadata import version
from pathlib import Path
from typing import Any, cast

os.environ["HF_HUB_DISABLE_XET"] = "1"  # plain HTTP, as the worker ran (read at import)
os.environ["HF_HUB_DISABLE_PROGRESS_BARS"] = "1"
os.environ["HF_HUB_DISABLE_SYMLINKS_WARNING"] = "1"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))  # tests/, for hub_mirror

import huggingface_hub
import huggingface_hub.file_download
import pytest
from hub_mirror import HubMirror, point_huggingface_hub_at
from huggingface_hub.errors import CorruptedCacheException
from huggingface_hub.utils._cache_manager import _scan_cached_repo

from vt_api.adapters import model_download
from vt_api.adapters.model_files import DOWNLOADING_MARKER, HfModelFiles

OUTPUT = Path(__file__).with_name("model_files.json")

KOKORO = "ggml-org/Kokoro-82M-GGUF"
KOKORO_MODEL = "Kokoro-82M-F32.gguf"
KOKORO_MMPROJ = "mmproj-Kokoro-82M-F16.gguf"
GGML = "ggerganov/whisper.cpp"
BASE_FILE = "ggml-base.en-q8_0.bin"
SMALL_FILE = "ggml-small.en-q8_0.bin"
BASE_Q8 = f"{GGML}/{BASE_FILE}"
SMALL_Q8 = f"{GGML}/{SMALL_FILE}"
NESTED = "voice-tutor-tests/nested"

# Distinct contents, small enough for the golden.
REPOS: dict[str, dict[str, bytes]] = {
    KOKORO: {
        KOKORO_MODEL: bytes(range(256)) * 8,
        KOKORO_MMPROJ: b"mmproj-" * 200,
    },
    GGML: {
        BASE_FILE: bytes(reversed(range(256))) * 6,
        SMALL_FILE: b"small-" * 300,
    },
    NESTED: {
        "model.bin": b"model " * 100,
        "voices/af.bin": b"af-voice " * 50,
    },
}

# The unit tests' names (`test_model_files.py`): its whisper.cpp ids, and its whole repositories.
BASE = f"{GGML}/ggml-base.en.bin"
SMALL = f"{GGML}/ggml-small.en-q8_0.bin"
MEDIUM = f"{GGML}/ggml-medium.en-q5_0.bin"
GGML_REPO = "models--ggerganov--whisper.cpp"
KOKORO_REPO = "models--ggml-org--Kokoro-82M-GGUF"
KOKORO_FILES = (("Kokoro-82M-F32.gguf", "aaa"), ("mmproj-Kokoro-82M-F16.gguf", "bbb"))
REV = "c0ffee" + "0" * 34
BASE_AND_SMALL = [("r2", "ggml-base.en.bin", "aaa"), ("r1", "ggml-small.en-q8_0.bin", "bbb")]

IDS = [
    BASE,
    SMALL,
    MEDIUM,
    BASE_Q8,
    SMALL_Q8,
    f"{GGML}/ggml-none.bin",
    GGML,
    KOKORO,
    NESTED,
    "org/m",
    "org/writing",
    "org/killed",
    "org/complete",
    "org/stray",
    "org/absent",
    "other/repo/file.bin",
    "Systran/faster-whisper-tiny.en",
]
"""Every id `answers` asks about."""


# ---------------------------------------------------------------- trees


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def printable(data: bytes) -> bool:
    return len(data) <= 1024 and all(32 <= b < 127 or b in (9, 10) for b in data)


def tree(root: Path) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        relative = path.relative_to(root).as_posix()
        if path.is_symlink():
            target = path.readlink().as_posix()
            entries.append({"path": relative, "kind": "symlink", "target": target})
        elif path.is_dir():
            entries.append({"path": relative, "kind": "dir"})
        else:
            data = path.read_bytes()
            entry: dict[str, Any] = {
                "path": relative,
                "kind": "file",
                "size": len(data),
                "sha256": sha256(data),
            }
            if printable(data):
                entry["text"] = data.decode("ascii")
            entries.append(entry)
    return entries


def scan(root: Path) -> list[dict[str, Any]]:
    folders: list[dict[str, Any]] = []
    for folder in sorted(root.iterdir(), key=lambda p: p.name):
        if folder.name == ".locks" or not folder.is_dir():  # as scan_cache_dir skips them
            continue
        try:
            repo = _scan_cached_repo(folder)
        except CorruptedCacheException as error:
            folders.append({"folder": folder.name, "corrupted": type(error).__name__})
            continue
        revisions = []
        for revision in sorted(repo.revisions, key=lambda r: r.commit_hash):
            files = sorted(
                (
                    {
                        "file_name": file.file_name,
                        "file_path": file.file_path.relative_to(root).as_posix(),
                        "blob_path": file.blob_path.relative_to(root).as_posix(),
                        "size_on_disk": file.size_on_disk,
                    }
                    for file in revision.files
                ),
                key=lambda f: cast("str", f["file_path"]),
            )
            revisions.append(
                {
                    "commit_hash": revision.commit_hash,
                    "refs": sorted(revision.refs),
                    "snapshot_path": revision.snapshot_path.relative_to(root).as_posix(),
                    "files": files,
                }
            )
        folders.append(
            {
                "folder": folder.name,
                "repo_id": repo.repo_id,
                "repo_type": repo.repo_type,
                "refs": sorted(repo.refs),
                "revisions": revisions,
            }
        )
    return folders


def answers(root: Path) -> dict[str, Any]:
    before = tree(root)
    files = HfModelFiles(root, single_file_repos={GGML})
    if tree(root) != before:
        raise AssertionError(f"Building HfModelFiles changed {root}.")

    async def ask() -> dict[str, Any]:
        return {
            "present": sorted(await files.present(IDS)),
            "incomplete": sorted(await files.incomplete()),
            "snapshot_path": {i: await files.snapshot_path(i) for i in IDS},
            "snapshot_dir": {i: await files.snapshot_dir(i) for i in IDS},
        }

    return asyncio.run(ask())


def readings(root: Path) -> dict[str, Any]:
    """The tree, `scan` and `answers`, checked against each other."""
    read: dict[str, Any] = {"tree": tree(root), "scan": scan(root), "answers": answers(root)}
    scanned = {
        file["file_path"]
        for folder in read["scan"]
        for revision in folder.get("revisions", [])
        for file in revision["files"]
    }
    snapshots = {
        revision["snapshot_path"]
        for folder in read["scan"]
        for revision in folder.get("revisions", [])
    }
    whole = {folder["folder"] for folder in read["scan"] if "corrupted" not in folder}
    for path in read["answers"]["snapshot_path"].values():
        if path is not None and path.split("/", 1)[0] in whole and path not in scanned:
            raise AssertionError(f"snapshot_path {path} is not a file scan_cache_dir reads.")
    for path in read["answers"]["snapshot_dir"].values():
        if path is not None and path.split("/", 1)[0] in whole and path not in snapshots:
            raise AssertionError(f"snapshot_dir {path} is not a revision scan_cache_dir reads.")
    return read


# ---------------------------------------------------------------- downloads


def downloads() -> tuple[dict[str, Any], dict[str, Any]]:
    scenarios: list[tuple[str, Sequence[str], bool, bool]] = [
        ("whole_repository", [KOKORO], True, True),
        ("single_file", [BASE_Q8], True, True),
        ("nested_files", [NESTED], True, True),
        ("whole_repository_moved", [KOKORO], True, False),
        ("single_file_moved", [BASE_Q8], True, False),
        ("nested_files_moved", [NESTED], True, False),
        ("snapshot_download", [KOKORO, BASE_Q8], False, True),
    ]
    recorded: dict[str, Any] = {}
    with HubMirror(REPOS) as mirror, pytest.MonkeyPatch.context() as patch:
        point_huggingface_hub_at(mirror.url, patch)
        patch.setattr(os, "nice", lambda _increment: 0, raising=False)  # not this process
        hub = {
            repo_id: {
                "commit": mirror.commit(repo_id),
                "files": {
                    name: {
                        "hex": data.hex(),
                        "sha256": mirror.etag(repo_id, name),
                        "size": len(data),
                    }
                    for name, data in files.items()
                },
            }
            for repo_id, files in REPOS.items()
        }
        try:
            for name, models, resumable, symlinks in scenarios:
                with tempfile.TemporaryDirectory() as tmp, pytest.MonkeyPatch.context() as links:
                    if not symlinks:
                        links.setattr(
                            huggingface_hub.file_download,
                            "are_symlinks_supported",
                            lambda *_args: False,
                        )
                    cache = Path(tmp) / "hub"
                    for model_id in models:
                        argv = [model_id, str(cache), *(["--resume"] if resumable else [])]
                        if model_download.main(argv) != 0:
                            raise AssertionError(f"{name}: the worker failed on {model_id}.")
                    recorded[name] = {
                        "models": list(models),
                        "resumable": resumable,
                        "symlinks": symlinks,
                        **readings(cache),
                    }
        finally:
            huggingface_hub.close_session()
    return hub, recorded


# ---------------------------------------------------------------- layouts


def make_repo(
    cache: Path, model_id: str, *, blobs: Sequence[str] = ("f00d",), marked: bool = False
) -> Path:
    repo = cache / ("models--" + model_id.replace("/", "--"))
    (repo / "blobs").mkdir(parents=True)
    for name in blobs:
        (repo / "blobs" / name).write_bytes(b"x" * 10)
    (repo / "refs").mkdir()
    (repo / "refs" / "main").write_text("0" * 40)
    if marked:
        (repo / DOWNLOADING_MARKER).touch()
    return repo


def link(repo: Path, revision: str, file: str, etag: str | None) -> None:
    snapshot = repo / "snapshots" / revision
    (snapshot / file).parent.mkdir(parents=True, exist_ok=True)
    depth = "../" * (2 + file.count("/"))
    (snapshot / file).symlink_to(f"{depth}blobs/{etag or 'missing'}")
    if etag is not None:
        (repo / "blobs").mkdir(exist_ok=True)
        (repo / "blobs" / etag).write_bytes(b"x" * 10)


def ggml_repo(cache: Path, *, files: Sequence[tuple[str, str, str | None]]) -> Path:
    repo = cache / GGML_REPO
    (repo / "refs").mkdir(parents=True)
    (repo / "refs" / "main").write_text("r2")
    for revision, file, etag in files:
        link(repo, revision, file, etag)
    return repo


def kokoro_repo(
    cache: Path, *, files: Sequence[tuple[str, str | None]] = KOKORO_FILES, refs: bool = True
) -> Path:
    repo = cache / KOKORO_REPO
    (repo / "refs").mkdir(parents=True)
    if refs:
        (repo / "refs" / "main").write_text(REV)
    for file, etag in files:
        link(repo, REV, file, etag)
    return repo


def kokoro_copies(cache: Path) -> None:
    snapshot = kokoro_repo(cache, files=[]) / "snapshots" / REV
    snapshot.mkdir(parents=True)
    for file, _etag in KOKORO_FILES:
        (snapshot / file).write_bytes(b"x" * 10)


def ggml_copies(cache: Path) -> None:
    repo = ggml_repo(cache, files=[])
    for revision, file, _etag in BASE_AND_SMALL:
        (repo / "snapshots" / revision).mkdir(parents=True, exist_ok=True)
        (repo / "snapshots" / revision / file).write_bytes(b"x" * 10)
    (repo / "blobs").mkdir()


def with_files(build: Callable[[Path], object], *extra: tuple[str, str]) -> Callable[[Path], None]:
    """`build`, then each `(path, text)` of `extra` written under the cache."""

    def built(cache: Path) -> None:
        build(cache)
        for relative, text in extra:
            (cache / relative).parent.mkdir(parents=True, exist_ok=True)
            (cache / relative).write_text(text)

    return built


def without(build: Callable[[Path], object], *relatives: str) -> Callable[[Path], None]:
    def built(cache: Path) -> None:
        build(cache)
        for relative in relatives:
            (cache / relative).unlink()

    return built


def whole_repos(cache: Path) -> None:
    make_repo(cache, "org/writing", blobs=("f00d", "beef.1a2b.incomplete"))
    make_repo(cache, "org/killed", marked=True)
    make_repo(cache, "org/complete")
    make_repo(cache, "org/stray", blobs=("f00d", "f00d.1a2b3c4d.incomplete"))


def nested_repo(*, dangling: bool) -> Callable[[Path], None]:
    def built(cache: Path) -> None:
        repo = cache / ("models--" + NESTED.replace("/", "--"))
        (repo / "refs").mkdir(parents=True)
        (repo / "refs" / "main").write_text(REV)
        link(repo, REV, "model.bin", "aaa")
        link(repo, REV, "voices/af.bin", None if dangling else "bbb")

    return built


LAYOUTS: dict[str, Callable[[Path], object]] = {
    "ggml_revisions": lambda c: ggml_repo(
        c, files=[*BASE_AND_SMALL, ("r2", "ggml-medium.en-q5_0.bin", None)]
    ),
    "ggml_refs_main_first": lambda c: ggml_repo(
        c, files=[("r1", "ggml-base.en.bin", "aaa"), ("r2", "ggml-base.en.bin", "aaa")]
    ),
    "ggml_base_marked": with_files(
        lambda c: ggml_repo(c, files=BASE_AND_SMALL), (f"{GGML_REPO}/{DOWNLOADING_MARKER}", BASE)
    ),
    "ggml_medium_downloading": with_files(
        lambda c: ggml_repo(c, files=[("r2", "ggml-base.en.bin", "aaa")]),
        (f"{GGML_REPO}/blobs/ccc.1a2b3c4d.incomplete", "x"),
        (f"{GGML_REPO}/{DOWNLOADING_MARKER}", MEDIUM),
    ),
    "ggml_old_incomplete": with_files(
        lambda c: ggml_repo(c, files=BASE_AND_SMALL), (f"{GGML_REPO}/blobs/ccc.incomplete", "x")
    ),
    "ggml_nothing_complete": with_files(
        lambda c: ggml_repo(c, files=[]), (f"{GGML_REPO}/blobs/ccc.1a2b.incomplete", "x")
    ),
    "ggml_copies": ggml_copies,
    "kokoro": kokoro_repo,
    "kokoro_unfinished_blob": with_files(kokoro_repo, (f"{KOKORO_REPO}/blobs/ccc.incomplete", "x")),
    "kokoro_marked": with_files(kokoro_repo, (f"{KOKORO_REPO}/{DOWNLOADING_MARKER}", KOKORO)),
    "kokoro_empty_marker": with_files(kokoro_repo, (f"{KOKORO_REPO}/{DOWNLOADING_MARKER}", "")),
    "kokoro_no_refs": without(kokoro_repo, f"{KOKORO_REPO}/refs/main"),
    "kokoro_refs_with_newline": with_files(kokoro_repo, (f"{KOKORO_REPO}/refs/main", REV + "\n")),
    "kokoro_stray_incompletes": with_files(
        kokoro_repo,
        (f"{KOKORO_REPO}/blobs/aaa.1a2b3c4d.incomplete", "x"),
        (f"{KOKORO_REPO}/blobs/bbb.incomplete", "x"),
    ),
    "kokoro_dangling": lambda c: kokoro_repo(
        c, files=[KOKORO_FILES[0], ("mmproj-Kokoro-82M-F16.gguf", None)]
    ),
    "kokoro_refs_moved": with_files(kokoro_repo, (f"{KOKORO_REPO}/refs/main", "d" * 40)),
    "kokoro_empty_snapshot": lambda c: (kokoro_repo(c, files=[]) / "snapshots" / REV).mkdir(
        parents=True
    ),
    "kokoro_no_snapshots": lambda c: kokoro_repo(c, files=[]),
    "kokoro_copies": kokoro_copies,
    "whole_repos": whole_repos,
    "empty_marker": lambda c: make_repo(c, "org/m", marked=True),
    "mixed": lambda c: (kokoro_repo(c), ggml_repo(c, files=BASE_AND_SMALL)),
    "nested": nested_repo(dangling=False),
    "nested_dangling": nested_repo(dangling=True),
}


def layouts() -> dict[str, Any]:
    recorded: dict[str, Any] = {}
    for name, build in LAYOUTS.items():
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / "hub"
            cache.mkdir()
            build(cache)
            recorded[name] = readings(cache)
            shutil.rmtree(cache)
    return recorded


def main() -> None:
    hub, downloaded = downloads()
    golden = {
        "huggingface_hub": version("huggingface_hub"),
        "marker": DOWNLOADING_MARKER,
        "single_file_repos": [GGML],
        "ids": IDS,
        "hub": hub,
        "downloads": downloaded,
        "layouts": layouts(),
    }
    OUTPUT.write_text(json.dumps(golden, indent=2, sort_keys=True) + "\n")
    print(f"wrote {OUTPUT} ({OUTPUT.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
