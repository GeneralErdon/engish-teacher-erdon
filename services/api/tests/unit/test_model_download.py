"""The download worker against a local Hugging Face Hub (`hub_mirror`).

With `--resume` the worker fetches each file itself: `get_hf_file_metadata` for its ETag, then
`http_get` appending to `blobs/<etag>.incomplete` (a fixed name) from where it stopped, so a
download cut by a failure, a full disk or a closed app continues on the next try. Without it,
`snapshot_download` as before. Most tests run the worker in this process, with
`huggingface_hub` pointed at the mirror; the last ones run it as `HfModelFiles` does, as a
process with `HF_ENDPOINT` set.
"""

import asyncio
import errno
import json
import os
import signal
import sys
from collections.abc import Iterator
from pathlib import Path
from typing import Any, BinaryIO

import huggingface_hub
import huggingface_hub.file_download
import pytest
from hub_mirror import HubMirror, point_huggingface_hub_at

from vt_api.adapters import model_download
from vt_api.adapters.model_files import DOWNLOADING_MARKER, HfModelFiles
from vt_api.domain.speech import KOKORO_MMPROJ_FILE, KOKORO_MODEL_FILE, SpeechSettingsError

KOKORO = "ggml-org/Kokoro-82M-GGUF"
KOKORO_REPO = "models--ggml-org--Kokoro-82M-GGUF"
GGML = "ggerganov/whisper.cpp"
GGML_REPO = "models--ggerganov--whisper.cpp"
BASE_Q8 = "ggml-base.en-q8_0.bin"
SMALL_Q8 = "ggml-small.en-q8_0.bin"
BASE_Q8_ID = f"{GGML}/{BASE_Q8}"

# Distinct contents, a few hundred kB each: more than one read from the socket.
REPOS = {
    KOKORO: {
        KOKORO_MODEL_FILE: bytes(range(256)) * 600,
        KOKORO_MMPROJ_FILE: b"mmproj-" * 40_000,
    },
    GGML: {
        BASE_Q8: bytes(reversed(range(256))) * 1000,
        SMALL_Q8: b"small-" * 50_000,
    },
}


@pytest.fixture
def hub(monkeypatch: pytest.MonkeyPatch) -> Iterator[HubMirror]:
    with HubMirror(REPOS) as mirror:
        point_huggingface_hub_at(mirror.url, monkeypatch)
        monkeypatch.setattr(os, "nice", lambda _increment: 0, raising=False)  # not this process
        try:
            yield mirror
        finally:
            huggingface_hub.close_session()  # its connections to the mirror


@pytest.fixture
def cache(tmp_path: Path) -> Path:
    return tmp_path / "hub"


def write_partial(cache: Path, mirror: HubMirror, repo_id: str, file: str) -> int:
    """The first half of `file` as an earlier attempt left it; returns its size."""
    data = mirror.data(repo_id, file)
    blobs = cache / repo_folder(repo_id) / "blobs"
    blobs.mkdir(parents=True, exist_ok=True)
    (blobs / f"{mirror.etag(repo_id, file)}.incomplete").write_bytes(data[: len(data) // 2])
    return len(data) // 2


def repo_folder(repo_id: str) -> str:
    return "models--" + repo_id.replace("/", "--")


async def test_worker_resumes_a_partial_blob(hub: HubMirror, cache: Path) -> None:
    half = write_partial(cache, hub, GGML, BASE_Q8)
    etag = hub.etag(GGML, BASE_Q8)
    repo = cache / GGML_REPO

    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    assert [(r.path.rsplit("/", 1)[-1], r.range) for r in hub.downloads()] == [
        (BASE_Q8, f"bytes={half}-")
    ]
    assert (repo / "blobs" / etag).read_bytes() == hub.data(GGML, BASE_Q8)
    assert not (repo / "blobs" / f"{etag}.incomplete").exists()
    assert (repo / "refs" / "main").read_text() == hub.commit(GGML)
    link = repo / "snapshots" / hub.commit(GGML) / BASE_Q8
    assert link.read_bytes() == hub.data(GGML, BASE_Q8)
    if link.is_symlink():  # where links are allowed, it points at the blob, as hf_hub's do
        assert link.resolve() == (repo / "blobs" / etag).resolve()
    files = HfModelFiles(cache, single_file_repos={GGML})
    assert await files.present({BASE_Q8_ID, f"{GGML}/{SMALL_Q8}"}) == {BASE_Q8_ID}
    assert await files.snapshot_path(BASE_Q8_ID) == (
        f"{GGML_REPO}/snapshots/{hub.commit(GGML)}/{BASE_Q8}"
    )


async def test_worker_downloads_a_whole_repository_with_resume(hub: HubMirror, cache: Path) -> None:
    repo = cache / KOKORO_REPO
    commit = hub.commit(KOKORO)

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0

    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert (repo / "snapshots" / commit / file).read_bytes() == hub.data(KOKORO, file)
        assert (repo / "blobs" / hub.etag(KOKORO, file)).exists()
    assert (repo / "refs" / "main").read_text() == commit
    assert not list((repo / "blobs").glob("*.incomplete"))
    assert sorted(r.path.rsplit("/", 1)[-1] for r in hub.downloads()) == sorted(
        [KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE]
    )
    assert all(r.range is None for r in hub.downloads())  # nothing to continue
    files = HfModelFiles(cache)
    assert await files.present({KOKORO}) == {KOKORO}
    assert await files.snapshot_dir(KOKORO) == f"{KOKORO_REPO}/snapshots/{commit}"

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0  # complete: no download

    assert len(hub.downloads()) == 2


async def test_worker_keeps_complete_blobs_and_continues_the_rest(
    hub: HubMirror, cache: Path
) -> None:
    """Killed between the two files of Kokoro: the model's blob is complete (not yet linked),
    the mmproj's is half-written."""
    repo = cache / KOKORO_REPO
    (repo / "blobs").mkdir(parents=True)
    model_blob = repo / "blobs" / hub.etag(KOKORO, KOKORO_MODEL_FILE)
    model_blob.write_bytes(hub.data(KOKORO, KOKORO_MODEL_FILE))
    half = write_partial(cache, hub, KOKORO, KOKORO_MMPROJ_FILE)

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0

    assert [(r.path.rsplit("/", 1)[-1], r.range) for r in hub.downloads()] == [
        (KOKORO_MMPROJ_FILE, f"bytes={half}-")
    ]
    snapshot = repo / "snapshots" / hub.commit(KOKORO)
    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert (snapshot / file).read_bytes() == hub.data(KOKORO, file)
    assert await HfModelFiles(cache).present({KOKORO}) == {KOKORO}


def test_worker_starts_over_when_the_server_ignores_the_range(hub: HubMirror, cache: Path) -> None:
    # Some CDNs answer a Range request with the whole file: the partial must not be kept in
    # front of it.
    hub.ignore_range = True
    write_partial(cache, hub, GGML, BASE_Q8)

    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    blob = cache / GGML_REPO / "blobs" / hub.etag(GGML, BASE_Q8)
    assert blob.read_bytes() == hub.data(GGML, BASE_Q8)


def test_worker_with_resume_fetches_only_the_one_file(hub: HubMirror, cache: Path) -> None:
    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    assert [r.path.rsplit("/", 1)[-1] for r in hub.downloads()] == [BASE_Q8]
    assert not (cache / GGML_REPO / "snapshots" / hub.commit(GGML) / SMALL_Q8).exists()


class WindowsDiskFullError(OSError):
    """What Windows raises when the disk is full: ERROR_DISK_FULL."""

    winerror = 112


@pytest.mark.parametrize(
    "error",
    [
        OSError(errno.ENOSPC, "No space left on device"),
        WindowsDiskFullError("There is not enough space on the disk"),
    ],
    ids=["ENOSPC", "winerror 112"],
)
def test_worker_reports_disk_full(
    hub: HubMirror,
    cache: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    error: OSError,
) -> None:
    half = write_partial(cache, hub, GGML, BASE_Q8)

    def http_get(url: str, temp_file: BinaryIO, **_kwargs: Any) -> None:  # hf_hub's names
        temp_file.write(b"y" * 10)  # some bytes made it to disk, then it filled up
        raise error

    monkeypatch.setattr(huggingface_hub.file_download, "http_get", http_get)
    monkeypatch.setattr(model_download, "http_get", http_get, raising=False)

    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 28

    assert model_download.EXIT_DISK_FULL == 28
    message = capsys.readouterr().err.strip()
    assert message
    assert len(message.splitlines()) == 1
    blobs = cache / GGML_REPO / "blobs"
    etag = hub.etag(GGML, BASE_Q8)
    assert (blobs / f"{etag}.incomplete").read_bytes() == (
        hub.data(GGML, BASE_Q8)[:half] + b"y" * 10
    )  # kept for the next try
    assert not (blobs / etag).exists()


@pytest.mark.skipif(not Path("/dev/full").exists(), reason="needs Linux's /dev/full")
def test_worker_reports_a_real_full_disk(hub: HubMirror, cache: Path) -> None:
    # Every write to /dev/full fails with ENOSPC, as on a full disk.
    blobs = cache / GGML_REPO / "blobs"
    blobs.mkdir(parents=True)
    (blobs / f"{hub.etag(GGML, BASE_Q8)}.incomplete").symlink_to("/dev/full")

    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 28


def test_worker_reports_other_errors_as_they_are(
    hub: HubMirror, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def http_get(*_args: object, **_kwargs: object) -> None:
        raise ConnectionResetError(errno.ECONNRESET, "Connection reset by peer")

    monkeypatch.setattr(huggingface_hub.file_download, "http_get", http_get)
    monkeypatch.setattr(model_download, "http_get", http_get, raising=False)

    try:
        code: int | None = model_download.main([BASE_Q8_ID, str(cache), "--resume"])
    except OSError:
        code = None  # raised: the process exits 1 with the error as its last line

    assert code != model_download.EXIT_DISK_FULL
    assert code != 0


async def test_worker_without_resume_is_unchanged(hub: HubMirror, cache: Path) -> None:
    # snapshot_download, as in Docker: a whole repository, then one file of another.
    assert model_download.main([KOKORO, str(cache)]) == 0
    assert model_download.main([BASE_Q8_ID, str(cache)]) == 0

    snapshot = cache / KOKORO_REPO / "snapshots" / hub.commit(KOKORO)
    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert (snapshot / file).read_bytes() == hub.data(KOKORO, file)
    assert not (cache / GGML_REPO / "snapshots" / hub.commit(GGML) / SMALL_Q8).exists()
    files = HfModelFiles(cache, single_file_repos={GGML})
    assert await files.present({KOKORO, BASE_Q8_ID, f"{GGML}/{SMALL_Q8}"}) == {
        KOKORO,
        BASE_Q8_ID,
    }


# ---------------------------------------------------------------- as HfModelFiles runs it


async def test_downloads_resume_through_the_worker_process(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    """The real worker in its own process, its `HF_ENDPOINT` from the environment, and the size
    from the mirror (`hub_total_size`): a partial left by an earlier attempt is continued, and
    counts as progress from the start (read while the worker waits at a gate)."""
    half = write_partial(cache, hub, GGML, BASE_Q8)
    (cache / GGML_REPO / DOWNLOADING_MARKER).write_text(BASE_Q8_ID)
    gate = tmp_path / "gate"
    files = wrapped_files(cache, Wrapped(tmp_path, gate=gate))

    download = asyncio.create_task(files.download(BASE_Q8_ID))
    first_reading = await held_progress(files, gate)
    await download

    assert first_reading == half
    assert [r.range for r in hub.downloads()] == [f"bytes={half}-"]
    assert await files.present({BASE_Q8_ID}) == {BASE_Q8_ID}
    assert await files.incomplete() == set()
    path = await files.snapshot_path(BASE_Q8_ID)
    assert path is not None
    assert (cache / path).read_bytes() == hub.data(GGML, BASE_Q8)


async def test_a_whole_repository_through_the_worker_process(hub: HubMirror, cache: Path) -> None:
    files = HfModelFiles(cache, poll_s=0.01, resume=True)

    await files.download(KOKORO)

    folder = await files.snapshot_dir(KOKORO)
    assert folder is not None
    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert (cache / folder / file).read_bytes() == hub.data(KOKORO, file)
    assert await files.present({KOKORO}) == {KOKORO}
    assert not (cache / KOKORO_REPO / DOWNLOADING_MARKER).exists()


LEARNERS_MODULE = "import os\nos._exit(3)  # the learner's module ran in the worker\n"
"""A module of the learner's that, run, ends the worker before it downloads anything."""


async def test_the_isolated_worker_downloads_apart_from_the_learners_python(
    hub: HubMirror, cache: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Final review: local mode's default worker command, `python -I -m
    vt_api.adapters.model_download`, still finds the api's own packages, and nothing of the
    learner's: neither a `sitecustomize` on their `PYTHONPATH` nor a `huggingface_hub.py` in
    the folder the api runs in (`-m` puts it first on `sys.path`, unless isolated)."""
    learners = tmp_path / "learner's folder"
    learners.mkdir()
    for module in ("sitecustomize", "huggingface_hub"):
        (learners / f"{module}.py").write_text(LEARNERS_MODULE)
    monkeypatch.setenv("PYTHONPATH", str(learners))
    monkeypatch.chdir(learners)
    files = HfModelFiles(cache, poll_s=0.01, resume=True, isolated=True)

    await files.download(KOKORO)

    folder = await files.snapshot_dir(KOKORO)
    assert folder is not None
    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert (cache / folder / file).read_bytes() == hub.data(KOKORO, file)
    assert await files.present({KOKORO}) == {KOKORO}


# ---------------------------------------------------------------- audit: interruptions

# The real worker, with what a test needs, run as `HfModelFiles` runs it. Arguments: a settings
# file, then the worker's own. It writes its pid to `pid_file`, reads the network in `chunk`-byte
# pieces (huggingface_hub reads 10 MB before it writes: a small file would land in one write),
# and, with `room`, writes to a disk that holds only `room` more bytes in this run: the write
# that does not fit stores what fits and fails with ENOSPC, as a full disk does. With `gate`, it
# starts only once that file exists (10 s at most), so a test reads the progress before it.
WORKER_WRAPPER = """\
import errno
import json
import os
import sys
import time
from pathlib import Path

import huggingface_hub.constants
import huggingface_hub.file_download

from vt_api.adapters import model_download

settings_file, *argv = sys.argv[1:]
settings = json.loads(Path(settings_file).read_text())
Path(settings["pid_file"]).write_text(str(os.getpid()))
huggingface_hub.constants.DOWNLOAD_CHUNK_SIZE = settings["chunk"]
if settings.get("room") is not None:
    left = [settings["room"]]
    real_get = huggingface_hub.file_download.http_get

    class SmallDisk:
        def __init__(self, file):
            self._file = file

        def write(self, data):
            fits = min(len(data), left[0])
            self._file.write(data[:fits])
            left[0] -= fits
            if fits < len(data):
                raise OSError(errno.ENOSPC, "No space left on device")
            return fits

        def __getattr__(self, name):
            return getattr(self._file, name)

    def small_disk_get(url, temp_file, **kwargs):
        return real_get(url, SmallDisk(temp_file), **kwargs)

    huggingface_hub.file_download.http_get = small_disk_get
    model_download.http_get = small_disk_get
if settings.get("gate") is not None:
    deadline = time.monotonic() + 10
    while not Path(settings["gate"]).exists() and time.monotonic() < deadline:
        time.sleep(0.01)
sys.exit(model_download.main(argv))
"""


class Wrapped:
    """The wrapped real worker: its settings (change them between runs) and its pid."""

    def __init__(
        self,
        tmp_path: Path,
        *,
        chunk: int = 64 * 1024,
        room: int | None = None,
        gate: Path | None = None,
    ) -> None:
        script = tmp_path / "wrapped_worker.py"
        script.write_text(WORKER_WRAPPER)
        self._settings = tmp_path / "worker.json"
        self._pid = tmp_path / "worker.pid"
        self.set(chunk=chunk, room=room, gate=gate)
        self.command = (sys.executable, str(script), str(self._settings))

    def set(
        self, *, chunk: int = 64 * 1024, room: int | None = None, gate: Path | None = None
    ) -> None:
        settings = {"pid_file": str(self._pid), "chunk": chunk, "room": room}
        gate_file = str(gate) if gate is not None else None
        self._settings.write_text(json.dumps({**settings, "gate": gate_file}))

    async def pid(self) -> int:
        async with asyncio.timeout(10):
            while True:
                if self._pid.exists() and (text := self._pid.read_text()):
                    return int(text)
                await asyncio.sleep(0.01)


def wrapped_files(cache: Path, worker: Wrapped, *, resume: bool = True) -> HfModelFiles:
    return HfModelFiles(
        cache, single_file_repos={GGML}, worker=worker.command, poll_s=0.01, resume=resume
    )


def open_gate(gate: Path) -> None:
    gate.touch()


async def held_progress(files: HfModelFiles, gate: Path) -> int:
    """The first positive progress reading while the worker waits at `gate`, then lets it go
    on. Nothing is written while it waits, so the reading is exact."""
    async with asyncio.timeout(10):
        while True:
            if (current := files.progress()) is not None and current[1].done_bytes > 0:
                open_gate(gate)
                return current[1].done_bytes
            await asyncio.sleep(0.005)


def written(partial: Path) -> bool:
    return partial.exists() and partial.stat().st_size > 0


async def until_written(partial: Path) -> None:
    """Polls: the bytes come from another process, which signals nothing."""
    async with asyncio.timeout(10):
        while True:
            if written(partial):
                return
            await asyncio.sleep(0.01)


def blob_files(cache: Path, repo: str = GGML_REPO) -> dict[str, bytes]:
    blobs = cache / repo / "blobs"
    return {p.name: p.read_bytes() for p in blobs.iterdir()} if blobs.exists() else {}


async def test_a_full_disk_midway_keeps_the_partial_and_try_again_continues(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    """Review Focus 4, through the real worker: the up-front check passed, then the disk
    filled up 100 000 bytes in. The learner frees space and tries again: the download continues
    from there."""
    worker = Wrapped(tmp_path, room=100_000)
    files = wrapped_files(cache, worker)
    data = hub.data(GGML, BASE_Q8)
    partial = cache / GGML_REPO / "blobs" / f"{hub.etag(GGML, BASE_Q8)}.incomplete"

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(BASE_Q8_ID)

    assert caught.value.status == 507
    assert caught.value.message.startswith(f"Not enough disk space to finish {BASE_Q8_ID}")
    assert partial.read_bytes() == data[:100_000]
    assert (cache / GGML_REPO / DOWNLOADING_MARKER).read_text() == BASE_Q8_ID
    assert await files.present({BASE_Q8_ID}) == set()
    assert files.progress() is None

    worker.set(room=None)  # space freed
    await files.download(BASE_Q8_ID)

    assert hub.downloads()[-1].range == "bytes=100000-"
    assert await files.present({BASE_Q8_ID}) == {BASE_Q8_ID}
    path = await files.snapshot_path(BASE_Q8_ID)
    assert path is not None
    assert (cache / path).read_bytes() == data
    assert not (cache / GGML_REPO / DOWNLOADING_MARKER).exists()


async def test_a_full_disk_midway_without_resume_leaves_nothing(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    # Docker: snapshot_download, the 507, and no files left behind.
    worker = Wrapped(tmp_path, room=100_000)
    files = wrapped_files(cache, worker, resume=False)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(BASE_Q8_ID)

    assert caught.value.status == 507
    assert caught.value.message.startswith(f"Not enough disk space to finish {BASE_Q8_ID}")
    assert not (cache / GGML_REPO).exists()


async def test_a_full_disk_between_the_files_of_kokoro_keeps_the_first(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    """The model file fits, its mmproj does not: the next try fetches only the rest of the
    mmproj."""
    model = hub.data(KOKORO, KOKORO_MODEL_FILE)
    worker = Wrapped(tmp_path, room=len(model) + 50_000)
    files = HfModelFiles(cache, worker=worker.command, poll_s=0.01, resume=True)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(KOKORO)

    assert caught.value.status == 507
    assert await files.present({KOKORO}) == set()
    assert await files.snapshot_dir(KOKORO) is None
    fetched = len(hub.downloads())

    worker.set(room=None)
    await files.download(KOKORO)

    again = hub.downloads()[fetched:]
    assert len(again) == 1  # the model file is not fetched again
    assert again[0].path.endswith(KOKORO_MMPROJ_FILE)
    assert again[0].range == "bytes=50000-"
    assert await files.present({KOKORO}) == {KOKORO}


@pytest.mark.skipif(sys.platform == "win32", reason="SIGKILL")
async def test_a_killed_worker_keeps_its_partial_and_the_next_try_continues(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    """The worker dies mid-download (killed, out of memory): the api reports the failure, the
    partial stays, and the next try continues it."""
    worker = Wrapped(tmp_path)
    files = wrapped_files(cache, worker)
    data = hub.data(GGML, BASE_Q8)
    partial = cache / GGML_REPO / "blobs" / f"{hub.etag(GGML, BASE_Q8)}.incomplete"
    hub.chunk_delay_s = 1.0  # 256 000 bytes in four pieces: three seconds to stop it in
    download = asyncio.create_task(files.download(BASE_Q8_ID))
    pid = await worker.pid()
    await until_written(partial)

    os.kill(pid, signal.SIGKILL)

    with pytest.raises(SpeechSettingsError) as caught:
        await download
    assert caught.value.status == 502
    kept = partial.read_bytes()
    assert 0 < len(kept) < len(data)
    assert data.startswith(kept)
    assert await files.present({BASE_Q8_ID}) == set()

    hub.chunk_delay_s = 0.0
    await files.download(BASE_Q8_ID)

    assert hub.downloads()[-1].range == f"bytes={len(kept)}-"
    assert await files.present({BASE_Q8_ID}) == {BASE_Q8_ID}
    assert blob_files(cache)[hub.etag(GGML, BASE_Q8)] == data


async def test_a_server_that_ignores_the_range_still_gives_the_right_file(
    hub: HubMirror, cache: Path
) -> None:
    """Some CDNs answer a Range request with the whole file (200): the partial is replaced,
    not kept in front of it."""
    hub.ignore_range = True
    half = write_partial(cache, hub, GGML, BASE_Q8)
    (cache / GGML_REPO / DOWNLOADING_MARKER).write_text(BASE_Q8_ID)
    files = HfModelFiles(cache, single_file_repos={GGML}, poll_s=0.01, resume=True)

    await files.download(BASE_Q8_ID)

    assert [r.range for r in hub.downloads()] == [f"bytes={half}-"]  # asked, and ignored
    assert blob_files(cache) == {hub.etag(GGML, BASE_Q8): hub.data(GGML, BASE_Q8)}
    assert await files.present({BASE_Q8_ID}) == {BASE_Q8_ID}


async def test_a_partial_longer_than_the_file_is_started_over(hub: HubMirror, cache: Path) -> None:
    """A partial the server cannot continue (longer than the file: 416) must not fail every
    try forever."""
    data = hub.data(GGML, BASE_Q8)
    blobs = cache / GGML_REPO / "blobs"
    blobs.mkdir(parents=True)
    (blobs / f"{hub.etag(GGML, BASE_Q8)}.incomplete").write_bytes(data + b"junk")

    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    assert blob_files(cache) == {hub.etag(GGML, BASE_Q8): data}


# ---------------------------------------------------------------- audit: never fetched twice


async def test_a_complete_model_is_never_fetched_again(hub: HubMirror, cache: Path) -> None:
    """Anti-goal: an update or a reinstall repeats no download. A new api on the same folder
    finds both models present, and downloading them again fetches no byte."""
    first = HfModelFiles(cache, single_file_repos={GGML}, poll_s=0.01, resume=True)
    await first.download(KOKORO)
    await first.download(BASE_Q8_ID)
    fetched = hub.requests()

    again = HfModelFiles(cache, single_file_repos={GGML}, poll_s=0.01, resume=True)
    assert await again.present({KOKORO, BASE_Q8_ID}) == {KOKORO, BASE_Q8_ID}
    await again.download(KOKORO)
    await again.download(BASE_Q8_ID)

    later = hub.requests()[len(fetched) :]
    assert [r for r in later if "/resolve/" in r.path] == []  # no HEAD, no GET of a file
    assert await again.present({KOKORO, BASE_Q8_ID}) == {KOKORO, BASE_Q8_ID}


def test_a_model_downloaded_without_resume_is_not_fetched_again_with_it(
    hub: HubMirror, cache: Path
) -> None:
    # A folder filled by snapshot_download (Docker, or an older app) is complete for the
    # resuming worker too.
    assert model_download.main([KOKORO, str(cache)]) == 0
    assert model_download.main([BASE_Q8_ID, str(cache)]) == 0
    fetched = len(hub.downloads())

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0
    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    assert len(hub.downloads()) == fetched


def test_a_model_downloaded_with_resume_is_complete_for_snapshot_download(
    hub: HubMirror, cache: Path
) -> None:
    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0
    fetched = len(hub.downloads())

    assert model_download.main([KOKORO, str(cache)]) == 0

    assert len(hub.downloads()) == fetched


# ---------------------------------------------------------------- audit: the Hub moved on


async def test_a_new_commit_with_the_same_file_continues_the_partial(
    hub: HubMirror, cache: Path
) -> None:
    half = write_partial(cache, hub, GGML, BASE_Q8)
    (cache / GGML_REPO / DOWNLOADING_MARKER).write_text(BASE_Q8_ID)
    commit = hub.publish(GGML, {**REPOS[GGML], "README.md": b"A new commit."})
    files = HfModelFiles(cache, single_file_repos={GGML}, poll_s=0.01, resume=True)

    await files.download(BASE_Q8_ID)

    assert [r.range for r in hub.downloads()] == [f"bytes={half}-"]
    assert (cache / GGML_REPO / "refs" / "main").read_text() == commit
    assert await files.snapshot_path(BASE_Q8_ID) == f"{GGML_REPO}/snapshots/{commit}/{BASE_Q8}"


async def test_a_whole_repository_whose_file_changed_is_present_once_downloaded(
    hub: HubMirror, cache: Path
) -> None:
    """The mmproj changed on the Hub since an earlier attempt wrote half of the old one: its
    partial can never be continued. Once the new files are complete the model is present, and
    nothing unfinished is left."""
    write_partial(cache, hub, KOKORO, KOKORO_MMPROJ_FILE)
    (cache / KOKORO_REPO / DOWNLOADING_MARKER).write_text(KOKORO)
    hub.publish(KOKORO, {**REPOS[KOKORO], KOKORO_MMPROJ_FILE: b"new mmproj " * 20_000})
    files = HfModelFiles(cache, poll_s=0.01, resume=True)

    await files.download(KOKORO)

    assert await files.present({KOKORO}) == {KOKORO}
    assert await files.snapshot_dir(KOKORO) == f"{KOKORO_REPO}/snapshots/{hub.commit(KOKORO)}"
    assert await files.incomplete() == set()
    assert not list((cache / KOKORO_REPO / "blobs").glob("*.incomplete"))


async def test_a_single_file_whose_content_changed_leaves_no_partial_behind(
    hub: HubMirror, cache: Path
) -> None:
    """Same for one file of a repository: the old partial of base q8 is of no use once the
    new file is complete. Its sibling stays."""
    assert model_download.main([f"{GGML}/{SMALL_Q8}", str(cache), "--resume"]) == 0
    write_partial(cache, hub, GGML, BASE_Q8)
    (cache / GGML_REPO / DOWNLOADING_MARKER).write_text(BASE_Q8_ID)
    hub.publish(GGML, {**REPOS[GGML], BASE_Q8: b"new base " * 30_000})
    files = HfModelFiles(cache, single_file_repos={GGML}, poll_s=0.01, resume=True)

    await files.download(BASE_Q8_ID)

    assert await files.present({BASE_Q8_ID, f"{GGML}/{SMALL_Q8}"}) == {
        BASE_Q8_ID,
        f"{GGML}/{SMALL_Q8}",
    }
    assert not list((cache / GGML_REPO / "blobs").glob("*.incomplete"))


async def test_cancel_removes_the_partial_of_an_older_file_too(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    write_partial(cache, hub, GGML, BASE_Q8)
    (cache / GGML_REPO / DOWNLOADING_MARKER).write_text(BASE_Q8_ID)
    hub.publish(GGML, {**REPOS[GGML], BASE_Q8: b"new base " * 30_000})
    hub.chunk_delay_s = 1.0  # three seconds to cancel it in
    worker = Wrapped(tmp_path)
    files = wrapped_files(cache, worker)
    download = asyncio.create_task(files.download(BASE_Q8_ID))
    new_partial = cache / GGML_REPO / "blobs" / f"{hub.etag(GGML, BASE_Q8)}.incomplete"
    await until_written(new_partial)

    await files.cancel()

    with pytest.raises(asyncio.CancelledError):
        await download
    assert not (cache / GGML_REPO).exists()


# ---------------------------------------------------------------- audit: no links allowed


async def test_without_symlinks_the_files_are_moved_into_the_snapshot(
    hub: HubMirror, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Windows without developer mode: huggingface_hub's helper moves each blob into the
    snapshot. The models are present, and a second download fetches nothing."""
    monkeypatch.setattr(
        huggingface_hub.file_download, "are_symlinks_supported", lambda *_args: False
    )
    half = write_partial(cache, hub, GGML, BASE_Q8)

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0
    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    snapshot = cache / KOKORO_REPO / "snapshots" / hub.commit(KOKORO)
    for file in (KOKORO_MODEL_FILE, KOKORO_MMPROJ_FILE):
        assert not (snapshot / file).is_symlink()
        assert (snapshot / file).read_bytes() == hub.data(KOKORO, file)
    assert hub.downloads()[-1].range == f"bytes={half}-"
    files = HfModelFiles(cache, single_file_repos={GGML}, resume=True)
    assert await files.present({KOKORO, BASE_Q8_ID}) == {KOKORO, BASE_Q8_ID}
    fetched = len(hub.downloads())

    assert model_download.main([KOKORO, str(cache), "--resume"]) == 0
    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0

    assert len(hub.downloads()) == fetched
    await files.delete(BASE_Q8_ID)
    assert await files.present({BASE_Q8_ID}) == set()


# ---------------------------------------------------------------- audit: concurrency


def marked(cache: Path, repo: str) -> bool:
    return (cache / repo / DOWNLOADING_MARKER).exists()


async def test_present_during_a_download_names_only_what_is_complete(
    hub: HubMirror, cache: Path, tmp_path: Path
) -> None:
    """Asked while Kokoro downloads (slowly), `present()` never names it, and keeps naming
    base q8, complete beforehand. An answer counts when the download's marker is still there
    after it: the download ran all along (it ends by removing the marker, then returns)."""
    assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0
    hub.chunk_delay_s = 0.05
    worker = Wrapped(tmp_path)
    files = HfModelFiles(
        cache, single_file_repos={GGML}, worker=worker.command, poll_s=0.01, resume=True
    )
    download = asyncio.create_task(files.download(KOKORO))
    answers: list[set[str]] = []
    folders: list[str | None] = []
    while not download.done():
        answer = await files.present({KOKORO, BASE_Q8_ID})
        folder = await files.snapshot_dir(KOKORO)
        if marked(cache, KOKORO_REPO):
            answers.append(answer)
            folders.append(folder)
        await asyncio.sleep(0.01)
    await download

    assert len(answers) >= 3
    assert all(answer == {BASE_Q8_ID} for answer in answers)
    assert set(folders) == {None}
    assert await files.present({KOKORO, BASE_Q8_ID}) == {KOKORO, BASE_Q8_ID}


# ---------------------------------------------------------------- audit: tokens


def test_a_token_is_not_sent_to_the_cdn(cache: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """The Hub sends large files from a CDN, by a signed URL: a learner's Hugging Face token
    must not go there (a signed S3 URL refuses a second credential, and the token is not the
    CDN's business). huggingface_hub drops it; the resuming worker must too."""
    with HubMirror(REPOS, cdn=True) as mirror:
        point_huggingface_hub_at(mirror.url, monkeypatch)
        monkeypatch.setattr(os, "nice", lambda _increment: 0, raising=False)
        monkeypatch.setattr(huggingface_hub.constants, "HF_HUB_DISABLE_IMPLICIT_TOKEN", False)
        monkeypatch.setenv("HF_TOKEN", "hf_a_learner_token")
        try:
            assert model_download.main([KOKORO, str(cache)]) == 0  # huggingface_hub's way
            assert model_download.main([BASE_Q8_ID, str(cache), "--resume"]) == 0
        finally:
            huggingface_hub.close_session()

        hub_files = [r for r in mirror.requests() if not r.cdn and "/resolve/" in r.path]
        assert hub_files
        assert all(r.authorization for r in hub_files)  # the Hub gets it
        assert len(mirror.downloads()) == 3
        assert [r.path for r in mirror.downloads() if r.authorization] == []
        blob = cache / GGML_REPO / "blobs" / mirror.etag(GGML, BASE_Q8)
        assert blob.read_bytes() == mirror.data(GGML, BASE_Q8)
