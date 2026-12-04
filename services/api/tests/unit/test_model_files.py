"""Model files in a Hugging Face cache folder, downloaded by a fake worker.

The fake writes the Hugging Face layout a few bytes at a time, as `huggingface_hub` does over
plain HTTP. Nothing here touches the network, the real worker command or `HfApi`.
"""

import asyncio
import json
import os
import shutil
import signal
import sys
import time
from collections.abc import Awaitable, Callable, Sequence
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import huggingface_hub
import pytest
from huggingface_hub import HfApi

from vt_api.adapters import model_download, model_files
from vt_api.adapters.model_files import DOWNLOADING_MARKER, HfModelFiles
from vt_api.domain.speech import SpeechSettingsError
from vt_api.ports.speech import ModelFiles

MODEL = "org/m"
REPO = "models--org--m"
TOTAL = 1000
MB = 1_000_000

# Arguments: steps, bytes per step, seconds between steps, mode; then the model id and the
# cache folder, as the real worker gets them. It refuses to run with Xet on.
FAKE_WORKER = """\
import os
import signal
import sys
import time
from pathlib import Path

steps, chunk, pause, mode, model_id, cache_dir = sys.argv[1:]
if os.environ.get("HF_HUB_DISABLE_XET") != "1":
    sys.exit("Xet must be off")
if mode == "stubborn":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
repo = Path(cache_dir) / ("models--" + "--".join(model_id.split("/")[:2]))
(repo / "refs").mkdir(parents=True, exist_ok=True)
(repo / "refs" / "main").write_text("0" * 40)
part = repo / "blobs" / "f00d.1a2b3c4d.incomplete"
for _ in range(int(steps)):
    part.parent.mkdir(parents=True, exist_ok=True)  # alive after a cancel, it would show
    with part.open("ab") as blob:
        blob.write(b"x" * int(chunk))
    time.sleep(float(pause))
if mode == "fail":
    sys.exit("Connection reset by peer")
part.rename(repo / "blobs" / "f00d")
"""


windows_has_no_sigterm = pytest.mark.skipif(
    sys.platform == "win32", reason="the worker ignores SIGTERM, which Windows does not have"
)


@pytest.fixture
def cache(tmp_path: Path) -> Path:
    return tmp_path / "hub"


def fake_worker(
    tmp_path: Path, *, steps: int = 10, pause: float = 0.03, mode: str = "ok"
) -> tuple[str, ...]:
    """Writes TOTAL bytes in `steps` steps, `pause` seconds apart."""
    script = tmp_path / "fake_worker.py"
    script.write_text(FAKE_WORKER)
    return (sys.executable, str(script), str(steps), str(TOTAL // steps), str(pause), mode)


def sized(total: int) -> Callable[[str], Awaitable[int]]:
    async def total_size(_model_id: str) -> int:
        return total

    return total_size


def hf_files(cache: Path, worker: Sequence[str]) -> HfModelFiles:
    return HfModelFiles(cache, total_size=sized(TOTAL), worker=worker, poll_s=0.01)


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


def gone_quiet(repo: Path) -> Path:
    """Dates every file in `repo` back past the staleness threshold."""
    then = time.time() - model_files.STALE_AFTER_S - 60
    for path in [repo, *repo.rglob("*")]:
        os.utime(path, (then, then), follow_symlinks=False)
    return repo


async def until_bytes_on_disk(files: HfModelFiles) -> None:
    """Polls: the bytes come from another process, which signals nothing."""
    async with asyncio.timeout(10):
        while True:
            if (current := files.progress()) is not None and current[1].done_bytes > 0:
                return
            await asyncio.sleep(0.005)


async def test_progress_counts_bytes_on_disk(tmp_path: Path, cache: Path) -> None:
    files = hf_files(cache, fake_worker(tmp_path))
    download = asyncio.create_task(files.download(MODEL))
    seen: list[int] = []
    while not download.done():
        if (current := files.progress()) is not None:
            model_id, progress = current
            assert model_id == MODEL
            assert progress.total_bytes in (None, TOTAL)  # None until the size is known
            seen.append(progress.done_bytes)
        await asyncio.sleep(0.005)
    await download

    assert files.progress() is None
    assert seen == sorted(seen)
    assert len(set(seen)) >= 3
    assert max(seen) <= TOTAL
    assert (cache / REPO / "blobs" / "f00d").stat().st_size == TOTAL


async def test_a_download_marks_its_folder_until_it_succeeds(tmp_path: Path, cache: Path) -> None:
    files = hf_files(cache, fake_worker(tmp_path))
    download = asyncio.create_task(files.download(MODEL))
    await until_bytes_on_disk(files)

    assert (cache / REPO / DOWNLOADING_MARKER).exists()
    await download
    assert not (cache / REPO / DOWNLOADING_MARKER).exists()
    assert (cache / REPO / "blobs" / "f00d").exists()


async def test_cancel_stops_the_worker_and_removes_partial_files(
    tmp_path: Path, cache: Path
) -> None:
    files = hf_files(cache, fake_worker(tmp_path, steps=1000, pause=0.01))
    download = asyncio.create_task(files.download(MODEL))
    await until_bytes_on_disk(files)

    await files.cancel()

    with pytest.raises(asyncio.CancelledError):
        await download
    assert files.progress() is None
    assert not (cache / REPO).exists()
    await asyncio.sleep(0.1)  # ten steps: a worker still running would bring the folder back
    assert not (cache / REPO).exists()
    await files.cancel()  # nothing left to cancel


@windows_has_no_sigterm
async def test_a_worker_that_ignores_terminate_is_killed(
    tmp_path: Path, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(model_files, "TERMINATE_GRACE_S", 0.1)
    files = hf_files(cache, fake_worker(tmp_path, steps=1000, pause=0.01, mode="stubborn"))
    download = asyncio.create_task(files.download(MODEL))
    await until_bytes_on_disk(files)

    async with asyncio.timeout(3):  # left alone, the worker would write for 10 s
        await files.cancel()

    assert download.cancelled()
    await asyncio.sleep(0.1)
    assert not (cache / REPO).exists()


@windows_has_no_sigterm
async def test_a_second_cancel_waits_for_the_first(
    tmp_path: Path, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(model_files, "TERMINATE_GRACE_S", 0.2)
    files = hf_files(cache, fake_worker(tmp_path, steps=1000, pause=0.01, mode="stubborn"))
    download = asyncio.create_task(files.download(MODEL))
    await until_bytes_on_disk(files)
    first = asyncio.create_task(files.cancel())
    await asyncio.sleep(0.05)  # the first cancel waits for the worker to exit

    await files.cancel()

    assert download.cancelled()
    assert not (cache / REPO).exists()
    await first


async def test_refuses_when_the_disk_is_too_small(
    tmp_path: Path, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(shutil, "disk_usage", lambda _path: SimpleNamespace(free=100 * MB))
    files = HfModelFiles(cache, total_size=sized(1000 * MB), worker=fake_worker(tmp_path))

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 507
    assert caught.value.message == (
        "Not enough disk space to download org/m: it needs 1100 MB and 100 MB are free."
    )
    assert not (cache / REPO).exists()  # the worker never ran
    assert files.progress() is None


async def test_a_failing_worker_is_an_error(tmp_path: Path, cache: Path) -> None:
    files = hf_files(cache, fake_worker(tmp_path, steps=2, mode="fail"))

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 502
    assert caught.value.message == "Downloading org/m failed: Connection reset by peer"
    assert not (cache / REPO).exists()
    assert files.progress() is None


async def test_an_unreachable_hub_is_an_error(tmp_path: Path, cache: Path) -> None:
    async def unreachable(_model_id: str) -> int:
        raise OSError("Network is unreachable")

    files = HfModelFiles(cache, total_size=unreachable, worker=fake_worker(tmp_path))

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 502
    assert caught.value.message == (
        "Could not get the size of org/m from Hugging Face: Network is unreachable"
    )
    assert files.progress() is None


def test_cleanup_removes_half_written_repos_once_quiet(cache: Path) -> None:
    writing = gone_quiet(make_repo(cache, "org/writing", blobs=("f00d", "beef.1a2b.incomplete")))
    killed = gone_quiet(make_repo(cache, "org/killed", marked=True))  # api killed between files
    complete = gone_quiet(make_repo(cache, "org/complete"))

    HfModelFiles(cache)

    assert not writing.exists()
    assert not killed.exists()
    assert complete.exists()


def test_cleanup_keeps_a_complete_repo_with_a_stray_incomplete(cache: Path) -> None:
    # huggingface_hub names each attempt's temporary file uniquely: a killed attempt leaves
    # one behind, beside the blob a later attempt finished.
    stray = gone_quiet(make_repo(cache, "org/stray", blobs=("f00d", "f00d.1a2b3c4d.incomplete")))

    HfModelFiles(cache)

    assert stray.exists()


def test_cleanup_keeps_a_download_still_being_written(cache: Path) -> None:
    preloading = make_repo(cache, "org/preloading", blobs=("beef.1a2b.incomplete",))  # Speaches

    HfModelFiles(cache)

    assert preloading.exists()


async def test_incomplete_names_half_written_models_however_recent(cache: Path) -> None:
    """A quick restart after a hard kill: `cleanup()` keeps these folders for now, and the
    server may list them, but they are not installed."""
    make_repo(cache, "org/writing", blobs=("f00d", "beef.1a2b.incomplete"))
    make_repo(cache, "org/killed", marked=True)
    make_repo(cache, "org/complete")
    make_repo(cache, "org/stray", blobs=("f00d", "f00d.1a2b3c4d.incomplete"))
    files: ModelFiles = HfModelFiles(cache)

    assert await files.incomplete() == {"org/writing", "org/killed"}


async def test_downloading_again_completes_a_killed_download(tmp_path: Path, cache: Path) -> None:
    make_repo(cache, MODEL, blobs=(), marked=True)
    files = hf_files(cache, fake_worker(tmp_path))
    assert await files.incomplete() == {MODEL}

    await files.download(MODEL)

    assert await files.incomplete() == set()
    assert (cache / REPO / "blobs" / "f00d").stat().st_size == TOTAL


async def test_delete_removes_the_repo_folder(cache: Path) -> None:
    doomed = make_repo(cache, MODEL)
    kept = make_repo(cache, "org/other")
    files: ModelFiles = HfModelFiles(cache)

    await files.delete(MODEL)
    await files.delete(MODEL)  # already gone: nothing to do

    assert not doomed.exists()
    assert kept.exists()


async def test_a_delete_that_fails_says_why(cache: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    make_repo(cache, MODEL)
    files = HfModelFiles(cache)

    def refuse(path: object, *_args: object, **_kwargs: object) -> None:
        raise PermissionError(13, "Permission denied", str(path))

    monkeypatch.setattr(shutil, "rmtree", refuse)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.delete(MODEL)

    assert caught.value.status == 500
    assert caught.value.message == "Could not delete org/m: Permission denied"


async def test_a_worker_that_cannot_start_leaves_nothing(tmp_path: Path, cache: Path) -> None:
    files = hf_files(cache, [str(tmp_path / "no-such-worker")])

    with pytest.raises(FileNotFoundError):
        await files.download(MODEL)

    assert not (cache / REPO).exists()
    assert files.progress() is None


@pytest.mark.parametrize("model_id", ["..", "org/../..", "org\\..\\..", "org--x/y"])
async def test_a_model_id_cannot_name_another_folder(cache: Path, model_id: str) -> None:
    files = HfModelFiles(cache)

    with pytest.raises(ValueError, match=r"(?i)repo.?id"):
        await files.delete(model_id)


def test_worker_calls_snapshot_download(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[dict[str, object]] = []
    niceness: list[int] = []

    def snapshot_download(**kwargs: object) -> str:
        calls.append(kwargs)
        return str(tmp_path)

    monkeypatch.setattr(huggingface_hub, "snapshot_download", snapshot_download)
    monkeypatch.setattr(os, "nice", niceness.append, raising=False)

    assert model_download.main([MODEL, str(tmp_path)]) == 0

    # a two-segment id fetches the whole repository: no `allow_patterns`
    assert calls == [{"repo_id": MODEL, "cache_dir": tmp_path}]
    assert niceness == [10]


def test_worker_runs_where_there_is_no_nice(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(huggingface_hub, "snapshot_download", lambda **_kwargs: str(tmp_path))
    monkeypatch.delattr(os, "nice", raising=False)

    assert model_download.main([MODEL, str(tmp_path)]) == 0


GGML = "ggerganov/whisper.cpp"
GGML_REPO = "models--ggerganov--whisper.cpp"
BASE = f"{GGML}/ggml-base.en.bin"
SMALL = f"{GGML}/ggml-small.en-q8_0.bin"
MEDIUM = f"{GGML}/ggml-medium.en-q5_0.bin"


def ggml_files(cache: Path, worker: Sequence[str] = ()) -> HfModelFiles:
    return HfModelFiles(
        cache,
        single_file_repos={GGML},
        total_size=sized(300),
        worker=worker,
        poll_s=0.01,
    )


def link(repo: Path, revision: str, file: str, etag: str | None) -> None:
    """`snapshots/<revision>/<file>` -> `../../blobs/<etag>`, as `huggingface_hub` writes it; the
    blob is 10 bytes, and absent for `None` (a dangling link)."""
    snapshot = repo / "snapshots" / revision
    snapshot.mkdir(parents=True, exist_ok=True)
    target = f"../../blobs/{etag or 'missing'}"
    (snapshot / file).symlink_to(target)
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


BASE_AND_SMALL = [("r2", "ggml-base.en.bin", "aaa"), ("r1", "ggml-small.en-q8_0.bin", "bbb")]


def test_worker_downloads_only_the_file(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # One repository, many independent files: `allow_patterns` keeps the worker to the one.
    calls: list[dict[str, object]] = []
    monkeypatch.setattr(huggingface_hub, "snapshot_download", lambda **kw: calls.append(kw))
    monkeypatch.setattr(os, "nice", lambda _increment: 0, raising=False)

    assert model_download.main([BASE, str(tmp_path)]) == 0

    assert calls == [
        {"repo_id": GGML, "allow_patterns": ["ggml-base.en.bin"], "cache_dir": tmp_path}
    ]


async def test_total_size_of_one_file_is_that_file(monkeypatch: pytest.MonkeyPatch) -> None:
    # ggml-base.en.bin is 147964211 bytes and ggml-small.en-q8_0.bin 264477561.
    siblings = [
        SimpleNamespace(rfilename="ggml-base.en.bin", size=147964211),
        SimpleNamespace(rfilename="ggml-small.en-q8_0.bin", size=264477561),
    ]
    monkeypatch.setattr(HfApi, "model_info", lambda *_a, **_k: SimpleNamespace(siblings=siblings))

    assert await model_files.hub_total_size(BASE) == 147964211
    assert await model_files.hub_total_size(GGML) == 147964211 + 264477561


@pytest.mark.parametrize("size", [0, None])
async def test_total_size_of_a_listed_empty_file_is_zero(
    monkeypatch: pytest.MonkeyPatch, size: int | None
) -> None:
    siblings = [SimpleNamespace(rfilename="ggml-base.en.bin", size=size)]
    monkeypatch.setattr(HfApi, "model_info", lambda *_a, **_k: SimpleNamespace(siblings=siblings))

    assert await model_files.hub_total_size(BASE) == 0


async def test_a_file_hugging_face_does_not_have_is_not_downloaded(
    tmp_path: Path, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The worker would fetch nothing and succeed, and the model would be activated without
    its file: refuse before it starts."""
    siblings = [SimpleNamespace(rfilename="ggml-base.en.bin", size=147964211)]
    monkeypatch.setattr(HfApi, "model_info", lambda *_a, **_k: SimpleNamespace(siblings=siblings))
    files = HfModelFiles(
        cache,
        single_file_repos={GGML},
        total_size=model_files.hub_total_size,
        worker=[str(tmp_path / "no-such-worker")],  # started, it would raise FileNotFoundError
    )

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MEDIUM)

    assert caught.value.status == 502
    assert caught.value.message == (
        "Hugging Face has no file ggml-medium.en-q5_0.bin in ggerganov/whisper.cpp."
    )
    assert not (cache / GGML_REPO).exists()
    assert files.progress() is None


async def test_single_file_progress_counts_only_the_new_file(tmp_path: Path, cache: Path) -> None:
    # The repository holds a complete 1 000-byte sibling; the worker writes 300 bytes into a
    # new `.incomplete` blob (the fake worker writes `f00d.1a2b3c4d.incomplete`).
    repo = ggml_repo(cache, files=[("r2", "ggml-small.en-q8_0.bin", "bbb")])
    (repo / "blobs" / "bbb").write_bytes(b"x" * 1000)
    files = ggml_files(cache, fake_worker(tmp_path, steps=3))
    download = asyncio.create_task(files.download(BASE))
    seen: list[int] = []
    while not download.done():
        if (current := files.progress()) is not None:
            seen.append(current[1].done_bytes)
        await asyncio.sleep(0.005)
    await download

    assert max(seen) == 300
    assert (repo / "blobs" / "bbb").stat().st_size == 1000


async def test_incomplete_names_the_file_being_downloaded(tmp_path: Path, cache: Path) -> None:
    # The marker holds the model id while the worker runs.
    ggml_repo(cache, files=BASE_AND_SMALL[1:])
    files = ggml_files(cache, fake_worker(tmp_path, steps=10, pause=0.05))
    download = asyncio.create_task(files.download(BASE))
    await until_bytes_on_disk(files)

    assert await files.incomplete() == {BASE}
    assert (cache / GGML_REPO / DOWNLOADING_MARKER).read_text() == BASE

    await download
    assert await files.incomplete() == set()


async def test_an_empty_marker_still_means_the_whole_repository(cache: Path) -> None:
    # Written by an older api.
    make_repo(cache, MODEL, marked=True)

    assert await HfModelFiles(cache, single_file_repos={GGML}).incomplete() == {MODEL}


async def test_present_and_snapshot_path(cache: Path) -> None:
    # refs/main is r2; base is linked in r2, small only in the older r1; medium's link dangles.
    ggml_repo(cache, files=[*BASE_AND_SMALL, ("r2", "ggml-medium.en-q5_0.bin", None)])
    files: ModelFiles = ggml_files(cache)

    assert await files.present({BASE, SMALL, MEDIUM, "Systran/faster-whisper-tiny.en"}) == {
        BASE,
        SMALL,
    }
    assert str(await files.snapshot_path(BASE)).endswith(
        f"{GGML_REPO}/snapshots/r2/ggml-base.en.bin"
    )
    assert str(await files.snapshot_path(SMALL)).endswith(
        f"{GGML_REPO}/snapshots/r1/ggml-small.en-q8_0.bin"
    )
    assert await files.snapshot_path(MEDIUM) is None
    assert await files.snapshot_path("Systran/faster-whisper-tiny.en") is None
    assert await files.snapshot_path(f"{GGML}/ggml-none.bin") is None
    assert await files.snapshot_path("other/repo/file.bin") is None


async def test_snapshot_path_is_relative_to_the_cache_and_prefers_refs_main(cache: Path) -> None:
    ggml_repo(cache, files=[("r1", "ggml-base.en.bin", "aaa"), ("r2", "ggml-base.en.bin", "aaa")])
    files = ggml_files(cache)

    assert await files.snapshot_path(BASE) == f"{GGML_REPO}/snapshots/r2/ggml-base.en.bin"


async def test_present_leaves_out_the_file_being_downloaded(cache: Path) -> None:
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    (repo / DOWNLOADING_MARKER).write_text(BASE)
    files = ggml_files(cache)

    assert await files.present({BASE}) == set()  # its link resolves, yet it is being replaced
    assert await files.present({BASE, SMALL}) == {SMALL}


async def test_delete_one_file_keeps_its_siblings(cache: Path) -> None:
    repo = ggml_repo(
        cache, files=[*BASE_AND_SMALL, ("r1", "ggml-base.en.bin", "aaa"), ("r3", "x.bin", "aaa")]
    )
    files: ModelFiles = ggml_files(cache)

    await files.delete(BASE)

    # The link of "x.bin" (another model) still uses blob aaa, so the blob stays.
    assert not (repo / "snapshots" / "r2" / "ggml-base.en.bin").is_symlink()
    assert not (repo / "snapshots" / "r1" / "ggml-base.en.bin").is_symlink()
    assert (repo / "blobs" / "aaa").exists()
    await files.delete(f"{GGML}/x.bin")
    assert not (repo / "blobs" / "aaa").exists()
    assert (repo / "snapshots" / "r1" / "ggml-small.en-q8_0.bin").exists()
    assert (repo / "blobs" / "bbb").exists()

    await files.delete(SMALL)

    assert not repo.exists()


async def test_deleting_the_last_file_spares_a_download_into_the_folder(cache: Path) -> None:
    """Medium is downloading into the folder, and has no link yet: removing base, the only
    complete file, must not remove the folder under it."""
    repo = ggml_repo(cache, files=[("r2", "ggml-base.en.bin", "aaa")])
    (repo / "blobs" / "ccc.1a2b3c4d.incomplete").write_bytes(b"x")
    (repo / DOWNLOADING_MARKER).write_text(MEDIUM)
    files: ModelFiles = ggml_files(cache)

    await files.delete(BASE)

    assert not (repo / "snapshots" / "r2" / "ggml-base.en.bin").is_symlink()
    assert not (repo / "blobs" / "aaa").exists()
    assert (repo / DOWNLOADING_MARKER).read_text() == MEDIUM
    assert (repo / "blobs" / "ccc.1a2b3c4d.incomplete").exists()


async def test_a_delete_of_a_file_that_is_not_there_is_fine(cache: Path) -> None:
    await ggml_files(cache).delete(BASE)


async def test_failed_single_file_download_keeps_its_siblings(tmp_path: Path, cache: Path) -> None:
    # The worker exits 1 after writing `f00d.1a2b3c4d.incomplete`.
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    files = ggml_files(cache, fake_worker(tmp_path, mode="fail"))

    with pytest.raises(SpeechSettingsError):
        await files.download(MEDIUM)

    assert not list((repo / "blobs").glob("*.incomplete"))
    assert not (repo / DOWNLOADING_MARKER).exists()
    assert await files.present({BASE, SMALL}) == {BASE, SMALL}


async def test_a_failed_first_file_download_leaves_no_folder(tmp_path: Path, cache: Path) -> None:
    files = ggml_files(cache, fake_worker(tmp_path, mode="fail"))

    with pytest.raises(SpeechSettingsError):
        await files.download(BASE)

    assert not (cache / GGML_REPO).exists()


async def test_a_cancelled_single_file_download_keeps_its_siblings(
    tmp_path: Path, cache: Path
) -> None:
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    files = ggml_files(cache, fake_worker(tmp_path, steps=100, pause=0.05))
    download = asyncio.create_task(files.download(MEDIUM))
    await until_bytes_on_disk(files)

    await files.cancel()
    with pytest.raises(asyncio.CancelledError):
        await download

    assert not list((repo / "blobs").glob("*.incomplete"))
    assert await files.present({BASE, SMALL}) == {BASE, SMALL}


def test_cleanup_of_a_stale_single_file_download_keeps_siblings(cache: Path) -> None:
    # A marker naming medium and an orphan `ccc.incomplete`, older than STALE_AFTER_S.
    repo = ggml_repo(cache, files=[*BASE_AND_SMALL, ("r2", "ggml-medium.en-q5_0.bin", None)])
    (repo / "blobs" / "ccc.1a2b3c4d.incomplete").write_bytes(b"x")
    (repo / DOWNLOADING_MARKER).write_text(MEDIUM)
    gone_quiet(repo)

    HfModelFiles(cache)

    assert not (repo / "blobs" / "ccc.1a2b3c4d.incomplete").exists()
    assert not (repo / DOWNLOADING_MARKER).exists()
    assert not (repo / "snapshots" / "r2" / "ggml-medium.en-q5_0.bin").is_symlink()
    assert (repo / "snapshots" / "r2" / "ggml-base.en.bin").exists()
    assert (repo / "snapshots" / "r1" / "ggml-small.en-q8_0.bin").exists()


def test_cleanup_without_a_marker_in_a_single_file_repo_keeps_siblings(cache: Path) -> None:
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    (repo / "blobs" / "ccc.incomplete").write_bytes(b"x")  # older huggingface_hub naming
    gone_quiet(repo)

    HfModelFiles(cache, single_file_repos={GGML})

    assert not (repo / "blobs" / "ccc.incomplete").exists()
    assert (repo / "snapshots" / "r2" / "ggml-base.en.bin").exists()
    assert (repo / "snapshots" / "r1" / "ggml-small.en-q8_0.bin").exists()


def test_cleanup_removes_a_single_file_repo_with_nothing_complete(cache: Path) -> None:
    repo = ggml_repo(cache, files=[])
    (repo / "blobs").mkdir()
    (repo / "blobs" / "ccc.1a2b.incomplete").write_bytes(b"x")
    gone_quiet(repo)

    HfModelFiles(cache, single_file_repos={GGML})

    assert not repo.exists()


# ---------------------------------------------------------------- whole repositories

KOKORO = "ggml-org/Kokoro-82M-GGUF"
KOKORO_REPO = "models--ggml-org--Kokoro-82M-GGUF"
KOKORO_FILES = (("Kokoro-82M-F32.gguf", "aaa"), ("mmproj-Kokoro-82M-F16.gguf", "bbb"))
REV = "c0ffee" + "0" * 34


def kokoro_repo(
    cache: Path, *, files: Sequence[tuple[str, str | None]] = KOKORO_FILES, refs: bool = True
) -> Path:
    """Kokoro as `huggingface_hub` leaves it: both files linked in the snapshot `refs/main`
    names."""
    repo = cache / KOKORO_REPO
    (repo / "refs").mkdir(parents=True)
    if refs:
        (repo / "refs" / "main").write_text(REV)
    for file, etag in files:
        link(repo, REV, file, etag)
    return repo


async def test_present_accepts_whole_repositories(cache: Path) -> None:
    repo = kokoro_repo(cache)
    files: ModelFiles = HfModelFiles(cache)

    assert await files.present({KOKORO, "org/absent"}) == {KOKORO}

    unfinished = repo / "blobs" / "ccc.incomplete"  # a third file, not finished
    unfinished.write_bytes(b"x")
    assert await files.present({KOKORO}) == set()
    unfinished.unlink()

    (repo / DOWNLOADING_MARKER).write_text(KOKORO)  # a download of ours writes into it
    assert await files.present({KOKORO}) == set()
    (repo / DOWNLOADING_MARKER).write_text("")  # an older api's marker
    assert await files.present({KOKORO}) == set()
    (repo / DOWNLOADING_MARKER).unlink()
    assert await files.present({KOKORO}) == {KOKORO}

    (repo / "refs" / "main").unlink()
    assert await files.present({KOKORO}) == set()


async def test_a_finished_blob_beside_a_stray_incomplete_is_present(cache: Path) -> None:
    # huggingface_hub names each attempt's temporary file uniquely: a killed attempt leaves
    # one beside the blob a later attempt finished.
    repo = kokoro_repo(cache)
    (repo / "blobs" / "aaa.1a2b3c4d.incomplete").write_bytes(b"x")
    (repo / "blobs" / "bbb.incomplete").write_bytes(b"x")  # our worker's fixed name

    assert await HfModelFiles(cache).present({KOKORO}) == {KOKORO}


@pytest.mark.parametrize(
    "broken",
    ["dangling link", "no snapshot of refs/main", "empty snapshot", "no snapshots"],
)
async def test_a_whole_repository_that_is_not_complete_is_absent(cache: Path, broken: str) -> None:
    match broken:
        case "dangling link":  # a blob that is gone
            kokoro_repo(cache, files=[KOKORO_FILES[0], ("mmproj-Kokoro-82M-F16.gguf", None)])
        case "no snapshot of refs/main":  # the revision moved: no file of it yet
            repo = kokoro_repo(cache)
            (repo / "refs" / "main").write_text("d" * 40)
        case "empty snapshot":
            repo = kokoro_repo(cache, files=[])
            (repo / "snapshots" / REV).mkdir(parents=True)
        case _:
            kokoro_repo(cache, files=[])
    files = HfModelFiles(cache)

    assert await files.present({KOKORO}) == set()
    assert await files.snapshot_dir(KOKORO) is None


async def test_a_whole_repository_of_copies_is_present(cache: Path) -> None:
    # Where symlinks are not allowed (Windows without developer mode), huggingface_hub moves
    # the blob into the snapshot.
    repo = kokoro_repo(cache, files=[])
    snapshot = repo / "snapshots" / REV
    snapshot.mkdir(parents=True)
    for file, _etag in KOKORO_FILES:
        (snapshot / file).write_bytes(b"x" * 10)

    assert await HfModelFiles(cache).present({KOKORO}) == {KOKORO}


async def test_present_mixes_whole_repositories_and_single_files(cache: Path) -> None:
    kokoro_repo(cache)
    ggml_repo(cache, files=BASE_AND_SMALL)
    files = ggml_files(cache)

    assert await files.present({KOKORO, BASE, SMALL, MEDIUM, "org/absent"}) == {
        KOKORO,
        BASE,
        SMALL,
    }


async def test_snapshot_dir(cache: Path) -> None:
    repo = kokoro_repo(cache)
    files: ModelFiles = HfModelFiles(cache)

    folder = await files.snapshot_dir(KOKORO)

    assert folder == f"{KOKORO_REPO}/snapshots/{REV}"  # POSIX, relative to the cache
    assert all((cache / folder / file).is_file() for file, _etag in KOKORO_FILES)
    assert await files.snapshot_dir("org/absent") is None

    (repo / DOWNLOADING_MARKER).write_text(KOKORO)
    assert await files.snapshot_dir(KOKORO) is None
    (repo / DOWNLOADING_MARKER).unlink()
    (repo / "blobs" / "ccc.incomplete").write_bytes(b"x")
    assert await files.snapshot_dir(KOKORO) is None


# ---------------------------------------------------------------- downloads that resume

# Arguments: a plan file and a log file; then what the real worker gets: the model id, the
# cache folder and, with resume, `--resume`. Each run takes the first step of the plan (a JSON
# list), logs its arguments and the size of the partial blob it found, waits `wait` seconds,
# then appends 100 bytes every `pause` seconds to `blobs/<etag>.incomplete` (`etag` defaults to
# f00d; a fixed name, as the real worker with `--resume` does) until it holds `until` bytes.
# With `hold` ([bytes, gate file]), once the partial holds that many bytes it writes no more
# until the gate file exists (10 s at most): a test reads the progress at a known point however
# loaded the machine is. Then, by `mode`:
#   ok:   renames it `blobs/<etag>`, links `snapshots/<REV>/<file>` to it (`model.gguf` for a
#         whole repository), writes refs/main;
#   fail: exits 1, "Connection reset by peer";
#   full: exits 28 (`EXIT_DISK_FULL`), "No space left on device".
RESUMABLE_WORKER = f"""\
import json
import sys
import time
from pathlib import Path

plan_file, log_file, *args = sys.argv[1:]
model_id, cache_dir = args[:2]
plan = json.loads(Path(plan_file).read_text())
step = plan.pop(0)
Path(plan_file).write_text(json.dumps(plan))
repo = Path(cache_dir) / ("models--" + "--".join(model_id.split("/")[:2]))
etag = step.get("etag", "f00d")
part = repo / "blobs" / (etag + ".incomplete")
found = part.stat().st_size if part.exists() else None
with open(log_file, "a") as log:
    log.write(json.dumps({{"args": args, "found": found}}) + "\\n")
time.sleep(step.get("wait", 0))
hold = step.get("hold")
while not part.exists() or part.stat().st_size < step.get("until", {TOTAL}):
    if hold is not None and (part.stat().st_size if part.exists() else 0) >= hold[0]:
        deadline = time.monotonic() + 10
        while not Path(hold[1]).exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        hold = None
    part.parent.mkdir(parents=True, exist_ok=True)  # alive after a cancel, it would show
    with part.open("ab") as blob:
        blob.write(b"x" * 100)
    time.sleep(step.get("pause", 0.01))
if step["mode"] == "fail":
    sys.exit("Connection reset by peer")
if step["mode"] == "full":
    sys.stderr.write("No space left on device\\n")
    sys.exit(28)
part.rename(repo / "blobs" / etag)
snapshot = repo / "snapshots" / "{REV}"
snapshot.mkdir(parents=True, exist_ok=True)
name = model_id.split("/")[2] if model_id.count("/") == 2 else "model.gguf"
(snapshot / name).unlink(missing_ok=True)
(snapshot / name).symlink_to("../../blobs/" + etag)
(repo / "refs").mkdir(exist_ok=True)
(repo / "refs" / "main").write_text("{REV}")
"""

# A worker that would write for ten seconds: the tests end it long before.
HANG = {"mode": "ok", "until": 10_000, "pause": 0.1}


class Planned:
    """The resumable fake worker, its plan and what each run logged."""

    def __init__(self, tmp_path: Path, *steps: dict[str, object]) -> None:
        script = tmp_path / "resumable_worker.py"
        script.write_text(RESUMABLE_WORKER)
        self._plan = tmp_path / "plan.json"
        self._plan.write_text(json.dumps(list(steps)))
        self._log = tmp_path / "runs.jsonl"
        self.command = (sys.executable, str(script), str(self._plan), str(self._log))

    def runs(self) -> list[dict[str, Any]]:
        if not self._log.exists():
            return []
        return [json.loads(line) for line in self._log.read_text().splitlines()]


def resumable(
    cache: Path, worker: Planned, *, resume: bool = True, single_file_repos: Sequence[str] = ()
) -> HfModelFiles:
    return HfModelFiles(
        cache,
        single_file_repos=single_file_repos,
        total_size=sized(TOTAL),
        worker=worker.command,
        poll_s=0.01,
        resume=resume,
    )


def partial(cache: Path, repo: str = REPO) -> Path:
    return cache / repo / "blobs" / "f00d.incomplete"


async def watch(files: HfModelFiles, download: asyncio.Task[None]) -> list[int]:
    """Every progress reading while the worker writes (its total known), until it ends."""
    seen: list[int] = []
    while not download.done():
        if (current := files.progress()) is not None and current[1].total_bytes == TOTAL:
            seen.append(current[1].done_bytes)
        await asyncio.sleep(0.005)
    return seen


def open_gate(gate: Path) -> None:
    gate.touch()


async def held_progress(files: HfModelFiles, gate: Path) -> int:
    """The first positive progress reading while the fake worker waits at `gate` (its `hold`),
    then lets it go on. Nothing is written while it waits, so the reading is exact."""
    async with asyncio.timeout(10):
        while True:
            if (current := files.progress()) is not None and current[1].done_bytes > 0:
                open_gate(gate)
                return current[1].done_bytes
            await asyncio.sleep(0.005)


async def until_worker_wrote(files: HfModelFiles, at_least: int = 1) -> None:
    """Polls, as `until_bytes_on_disk`, for `at_least` bytes."""
    async with asyncio.timeout(10):
        while True:
            if (current := files.progress()) is not None and current[1].done_bytes >= at_least:
                return
            await asyncio.sleep(0.005)


async def test_resume_keeps_partial_blobs_after_a_failure(tmp_path: Path, cache: Path) -> None:
    gate = tmp_path / "gate"
    worker = Planned(
        tmp_path,
        {"mode": "fail", "until": 500},
        {"mode": "ok", "hold": [0, str(gate)]},  # writes nothing until the test has looked
    )
    files = resumable(cache, worker)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 502
    assert caught.value.message == "Downloading org/m failed: Connection reset by peer"
    assert partial(cache).stat().st_size == 500  # kept, to continue
    assert (cache / REPO / DOWNLOADING_MARKER).exists()
    assert files.progress() is None
    assert await files.present({MODEL}) == set()
    assert await files.incomplete() == {MODEL}

    download = asyncio.create_task(files.download(MODEL))
    first_reading = await held_progress(files, gate)
    seen = await watch(files, download)
    await download

    first, second = worker.runs()
    assert first == {"args": [MODEL, str(cache), "--resume"], "found": None}
    assert second == {"args": [MODEL, str(cache), "--resume"], "found": 500}  # not emptied
    assert first_reading == 500  # the partial counts
    assert seen == sorted(seen)
    assert all(500 <= done <= TOTAL for done in seen)
    assert (cache / REPO / "blobs" / "f00d").stat().st_size == TOTAL
    assert not (cache / REPO / DOWNLOADING_MARKER).exists()
    assert await files.present({MODEL}) == {MODEL}
    assert await files.snapshot_dir(MODEL) == f"{REPO}/snapshots/{REV}"
    assert await files.incomplete() == set()


async def test_progress_with_resume_counts_only_the_partial_beyond_complete_blobs(
    tmp_path: Path, cache: Path
) -> None:
    # A single-file repository: a complete 1 000-byte sibling and a 300-byte partial of ours.
    repo = ggml_repo(cache, files=[("r2", "ggml-small.en-q8_0.bin", "bbb")])
    (repo / "blobs" / "bbb").write_bytes(b"x" * 1000)
    (repo / "blobs" / "f00d.incomplete").write_bytes(b"x" * 300)
    (repo / DOWNLOADING_MARKER).write_text(BASE)
    gate = tmp_path / "gate"
    worker = Planned(tmp_path, {"mode": "ok", "hold": [0, str(gate)]})
    files = resumable(cache, worker, single_file_repos=[GGML])

    download = asyncio.create_task(files.download(BASE))
    first_reading = await held_progress(files, gate)
    seen = await watch(files, download)
    await download

    assert first_reading == 300
    assert all(300 <= done <= TOTAL for done in seen)
    assert worker.runs()[0]["found"] == 300
    assert (repo / "blobs" / "bbb").stat().st_size == 1000


async def test_without_resume_the_worker_gets_the_model_and_the_folder_only(
    tmp_path: Path, cache: Path
) -> None:
    worker = Planned(tmp_path, {"mode": "fail", "until": 500})
    files = resumable(cache, worker, resume=False)

    with pytest.raises(SpeechSettingsError):
        await files.download(MODEL)

    assert worker.runs()[0]["args"] == [MODEL, str(cache)]
    assert not (cache / REPO).exists()  # today's behaviour: a failure leaves nothing


async def test_cancel_removes_partials_even_with_resume(tmp_path: Path, cache: Path) -> None:
    worker = Planned(tmp_path, {"mode": "fail", "until": 500}, HANG)
    files = resumable(cache, worker)
    with pytest.raises(SpeechSettingsError):
        await files.download(MODEL)
    download = asyncio.create_task(files.download(MODEL))
    await until_worker_wrote(files, 600)

    await files.cancel()

    with pytest.raises(asyncio.CancelledError):
        await download
    assert files.progress() is None
    assert not (cache / REPO).exists()
    await asyncio.sleep(0.3)  # three steps: a worker still running would bring the folder back
    assert not (cache / REPO).exists()


async def test_cancel_of_a_single_file_download_with_resume_keeps_its_siblings(
    tmp_path: Path, cache: Path
) -> None:
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    worker = Planned(tmp_path, HANG)
    files = resumable(cache, worker, single_file_repos=[GGML])
    download = asyncio.create_task(files.download(MEDIUM))
    await until_worker_wrote(files)

    await files.cancel()

    with pytest.raises(asyncio.CancelledError):
        await download
    assert not partial(cache, GGML_REPO).exists()
    assert not (repo / DOWNLOADING_MARKER).exists()
    assert await files.present({BASE, SMALL}) == {BASE, SMALL}


async def test_a_shutdown_cancellation_keeps_partials_with_resume(
    tmp_path: Path, cache: Path
) -> None:
    """The api shutting down cancels the download's task, not through `cancel()`: the worker
    stops, and the partial stays for the next start (Goal 7, "by closing the app")."""
    worker = Planned(tmp_path, HANG, {"mode": "ok"})
    files = resumable(cache, worker)
    download = asyncio.create_task(files.download(MODEL))
    await until_worker_wrote(files)

    download.cancel()
    with pytest.raises(asyncio.CancelledError):
        await download

    assert files.progress() is None
    kept = partial(cache).stat().st_size
    assert kept > 0
    assert (cache / REPO / DOWNLOADING_MARKER).exists()
    await asyncio.sleep(0.3)  # three steps: a worker still running would grow the partial
    assert partial(cache).stat().st_size == kept

    await files.download(MODEL)

    assert worker.runs()[1]["found"] == kept
    assert await files.present({MODEL}) == {MODEL}


async def test_a_shutdown_cancellation_without_resume_removes_the_partial(
    tmp_path: Path, cache: Path
) -> None:
    files = hf_files(cache, fake_worker(tmp_path, steps=1000, pause=0.01))
    download = asyncio.create_task(files.download(MODEL))
    await until_bytes_on_disk(files)

    download.cancel()
    with pytest.raises(asyncio.CancelledError):
        await download

    assert not (cache / REPO).exists()


def stale_partials(cache: Path) -> tuple[Path, Path, Path]:
    """A whole repository and a single-file one that a killed api left half-written, and a
    whole repository with an unfinished blob and no marker; all quiet for long."""
    killed = make_repo(cache, "org/killed", blobs=("f00d.incomplete",), marked=True)
    ggml = ggml_repo(cache, files=BASE_AND_SMALL)
    (ggml / "blobs" / "f00d.incomplete").write_bytes(b"x" * 10)
    (ggml / DOWNLOADING_MARKER).write_text(MEDIUM)
    unmarked = make_repo(cache, "org/unmarked", blobs=("aaa", "f00d.incomplete"))
    return gone_quiet(killed), gone_quiet(ggml), gone_quiet(unmarked)


def test_cleanup_spares_resumable_partials(cache: Path) -> None:
    killed, ggml, unmarked = stale_partials(cache)

    files = HfModelFiles(cache, single_file_repos={GGML}, resume=True)
    files.cleanup()

    assert (killed / "blobs" / "f00d.incomplete").stat().st_size == 10
    assert (killed / DOWNLOADING_MARKER).exists()
    assert (ggml / "blobs" / "f00d.incomplete").stat().st_size == 10
    assert (ggml / DOWNLOADING_MARKER).read_text() == MEDIUM
    assert (unmarked / "blobs" / "f00d.incomplete").exists()


def test_cleanup_without_resume_still_removes_stale_partials(cache: Path) -> None:
    killed, ggml, unmarked = stale_partials(cache)

    HfModelFiles(cache, single_file_repos={GGML})

    assert not killed.exists()
    assert not unmarked.exists()
    assert not (ggml / "blobs" / "f00d.incomplete").exists()
    assert not (ggml / DOWNLOADING_MARKER).exists()
    assert (ggml / "snapshots" / "r2" / "ggml-base.en.bin").exists()


async def test_disk_full_during_download_keeps_the_partial_with_resume(
    tmp_path: Path, cache: Path
) -> None:
    """Review Focus 4: the space check passed, then the disk filled up. The learner frees
    space and tries again: the download continues."""
    worker = Planned(tmp_path, {"mode": "full", "until": 500}, {"mode": "ok"})
    files = resumable(cache, worker)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 507
    assert caught.value.message.startswith("Not enough disk space to finish org/m")
    assert partial(cache).stat().st_size == 500
    assert (cache / REPO / DOWNLOADING_MARKER).exists()
    assert files.progress() is None

    await files.download(MODEL)  # "Try again"

    assert worker.runs()[1] == {"args": [MODEL, str(cache), "--resume"], "found": 500}
    assert await files.present({MODEL}) == {MODEL}


async def test_disk_full_during_download_without_resume_removes_the_partial(
    tmp_path: Path, cache: Path
) -> None:
    worker = Planned(tmp_path, {"mode": "full", "until": 500})
    files = resumable(cache, worker, resume=False)

    with pytest.raises(SpeechSettingsError) as caught:
        await files.download(MODEL)

    assert caught.value.status == 507
    assert caught.value.message.startswith("Not enough disk space to finish org/m")
    assert not (cache / REPO).exists()


async def test_delete_removes_a_resumable_partial(tmp_path: Path, cache: Path) -> None:
    worker = Planned(tmp_path, {"mode": "fail", "until": 500})
    files = resumable(cache, worker)
    with pytest.raises(SpeechSettingsError):
        await files.download(MODEL)

    await files.delete(MODEL)

    assert not (cache / REPO).exists()
    assert await files.incomplete() == set()


async def test_delete_removes_the_resumable_partial_of_a_single_file(
    tmp_path: Path, cache: Path
) -> None:
    """The learner gives up on a half-downloaded file: its partial goes, its siblings stay."""
    repo = ggml_repo(cache, files=BASE_AND_SMALL)
    worker = Planned(tmp_path, {"mode": "fail", "until": 500})
    files = resumable(cache, worker, single_file_repos=[GGML])
    with pytest.raises(SpeechSettingsError):
        await files.download(MEDIUM)
    assert partial(cache, GGML_REPO).exists()

    await files.delete(MEDIUM)

    assert not partial(cache, GGML_REPO).exists()
    assert not (repo / DOWNLOADING_MARKER).exists()
    assert await files.incomplete() == set()
    assert await files.present({BASE, SMALL}) == {BASE, SMALL}


async def test_try_again_needs_room_only_for_what_is_left(
    tmp_path: Path, cache: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Review Focus 4: the disk filled up 500 bytes into a 1 000-byte model. The learner frees
    room for the rest, with a margin, but not for the whole model again: "Try again" continues,
    as the partial already holds the first half."""
    worker = Planned(tmp_path, {"mode": "full", "until": 500}, {"mode": "ok"})
    files = resumable(cache, worker)
    with pytest.raises(SpeechSettingsError):
        await files.download(MODEL)
    monkeypatch.setattr(shutil, "disk_usage", lambda _path: SimpleNamespace(free=700))

    await files.download(MODEL)

    assert worker.runs()[1]["found"] == 500
    assert await files.present({MODEL}) == {MODEL}


async def test_a_sibling_download_does_not_count_another_files_partial(
    tmp_path: Path, cache: Path
) -> None:
    """Medium failed and kept 500 bytes. Base, a sibling in the same folder, then downloads:
    its progress is its own bytes only. Medium's partial survives it, and continues later."""
    repo = ggml_repo(cache, files=[("r2", "ggml-small.en-q8_0.bin", "bbb")])
    gate = tmp_path / "gate"
    worker = Planned(
        tmp_path,
        {"mode": "fail", "until": 500, "etag": "0dd"},
        {"mode": "ok", "etag": "ba5e", "hold": [100, str(gate)]},
        {"mode": "ok", "etag": "0dd"},
    )
    files = resumable(cache, worker, single_file_repos=[GGML])
    with pytest.raises(SpeechSettingsError):
        await files.download(MEDIUM)

    download = asyncio.create_task(files.download(BASE))
    # Base writes 100 bytes, then waits: medium's 500 bytes are not base's progress.
    first_reading = await held_progress(files, gate)
    await download

    assert first_reading == 100
    assert (repo / "blobs" / "0dd.incomplete").stat().st_size == 500
    await files.download(MEDIUM)
    assert worker.runs()[2]["found"] == 500
    assert await files.present({BASE, SMALL, MEDIUM}) == {BASE, SMALL, MEDIUM}


async def test_delete_frees_a_kept_partial_after_a_sibling_download(
    tmp_path: Path, cache: Path
) -> None:
    """Medium failed and kept 500 bytes; base then downloaded into the same folder. The
    learner gives up on medium: its partial goes, nothing else."""
    repo = ggml_repo(cache, files=[("r2", "ggml-small.en-q8_0.bin", "bbb")])
    worker = Planned(
        tmp_path,
        {"mode": "fail", "until": 500, "etag": "0dd"},
        {"mode": "ok", "etag": "ba5e"},
    )
    files = resumable(cache, worker, single_file_repos=[GGML])
    with pytest.raises(SpeechSettingsError):
        await files.download(MEDIUM)
    await files.download(BASE)

    await files.delete(MEDIUM)

    assert not (repo / "blobs" / "0dd.incomplete").exists()
    assert await files.present({BASE, SMALL}) == {BASE, SMALL}


# ---------------------------------------------------------------- the worker's process

# Arguments: a report file; then what the real worker gets. It writes how it was started to the
# report (its command line as the interpreter got it, whether it runs isolated, its environment,
# its parent, and on Linux its death signal), then exits 0, having fetched nothing.
REPORTING_WORKER = """\
import ctypes
import json
import os
import sys

report = {
    "command": sys.orig_argv,
    "isolated": sys.flags.isolated,
    "environment": dict(os.environ),
    "parent": os.getppid(),
    "death_signal": None,
}
if sys.platform == "linux":
    signal = ctypes.c_int(-1)
    ctypes.CDLL(None, use_errno=True).prctl(2, ctypes.byref(signal))  # PR_GET_PDEATHSIG
    report["death_signal"] = signal.value
with open(sys.argv[1], "w", encoding="utf-8") as file:
    json.dump(report, file)
"""


class Reporting:
    """The reporting fake worker, and what it reported."""

    def __init__(self, tmp_path: Path) -> None:
        self.script = tmp_path / "reporting_worker.py"
        self.script.write_text(REPORTING_WORKER)
        self.report_file = tmp_path / "report.json"
        self.command = (sys.executable, str(self.script), str(self.report_file))

    def report(self) -> dict[str, Any]:
        report: dict[str, Any] = json.loads(self.report_file.read_text(encoding="utf-8"))
        return report


def reporting_files(cache: Path, worker: Reporting, *, isolated: bool) -> HfModelFiles:
    """As local mode builds it (`resume`), isolated or not."""
    if not isolated:  # the argument as Docker leaves it: not given
        return HfModelFiles(
            cache, total_size=sized(TOTAL), worker=worker.command, poll_s=0.01, resume=True
        )
    return HfModelFiles(
        cache,
        total_size=sized(TOTAL),
        worker=worker.command,
        poll_s=0.01,
        resume=True,
        isolated=True,
    )


@pytest.fixture
def learners_python(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """The learner's own Python set-up, in the environment the api inherits from the desktop
    app: an interpreter that honoured it would load their packages first. (The tests' own
    `PYTHON_KEYRING_BACKEND`, from `conftest.py`, is one more.)"""
    site = tmp_path / "learner site"
    site.mkdir()
    monkeypatch.setenv("PYTHONPATH", str(site))
    monkeypatch.setenv("PYTHONUSERBASE", str(site))
    monkeypatch.setenv("PYTHONSTARTUP", str(site / "startup.py"))
    monkeypatch.setenv("PythonMixedCase", "seen")
    monkeypatch.setenv("pythonlowercase", "seen")
    monkeypatch.setenv("VOICE_TUTOR_TEST_INHERITED", "kept")


@pytest.mark.usefixtures("learners_python")
async def test_an_isolated_worker_ignores_the_learners_python(tmp_path: Path, cache: Path) -> None:
    """Final review: in local mode the bundled interpreter runs the worker with `-I` (no user
    site, no `PYTHONPATH`, not even the script's folder on `sys.path`) and without a single
    `PYTHON*` variable, whatever its case, so neither it nor anything it starts sees the
    learner's Python set-up. The rest of the environment, Xet off included, is as before."""
    worker = Reporting(tmp_path)
    files = reporting_files(cache, worker, isolated=True)

    await files.download(MODEL)

    report = worker.report()
    assert report["command"] == [
        sys.executable,
        "-I",
        str(worker.script),
        str(worker.report_file),
        MODEL,
        str(cache),
        "--resume",
    ]
    assert report["isolated"] == 1
    environment: dict[str, str] = report["environment"]
    assert [name for name in environment if name.upper().startswith("PYTHON")] == []
    assert environment["HF_HUB_DISABLE_XET"] == "1"
    assert environment["HF_HUB_DISABLE_PROGRESS_BARS"] == "1"
    assert environment["VOICE_TUTOR_TEST_INHERITED"] == "kept"
    assert environment["PATH"] == os.environ["PATH"]
    assert os.environ["PYTHONPATH"]  # the api's own environment is left as it was


@pytest.mark.skipif(sys.platform != "linux", reason="PR_SET_PDEATHSIG is Linux's")
async def test_an_isolated_worker_dies_with_the_api(tmp_path: Path, cache: Path) -> None:
    """Final review: a hard death of the api (killed, crashed) must not leave the worker
    downloading. It starts as the engines do (`_die_with_parent`): the api's own child, with
    SIGKILL as its parent-death signal."""
    worker = Reporting(tmp_path)
    files = reporting_files(cache, worker, isolated=True)

    await files.download(MODEL)

    report = worker.report()
    assert report["death_signal"] == signal.SIGKILL
    assert report["parent"] == os.getpid()  # no wrapper in between to outlive


@pytest.mark.usefixtures("learners_python")
async def test_a_worker_that_is_not_isolated_starts_as_before(tmp_path: Path, cache: Path) -> None:
    """Docker: the worker command as given, and the api's whole environment with Xet off."""
    worker = Reporting(tmp_path)
    files = reporting_files(cache, worker, isolated=False)

    await files.download(MODEL)

    report = worker.report()
    assert report["command"] == [
        sys.executable,
        str(worker.script),
        str(worker.report_file),
        MODEL,
        str(cache),
        "--resume",
    ]
    assert report["isolated"] == 0
    environment: dict[str, str] = report["environment"]
    assert environment["PYTHONPATH"] == os.environ["PYTHONPATH"]
    assert {"PYTHONMIXEDCASE", "PYTHONLOWERCASE"} <= {name.upper() for name in environment}
    assert environment["HF_HUB_DISABLE_XET"] == "1"
