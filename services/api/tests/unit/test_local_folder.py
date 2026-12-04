"""The learning folder on the local disk (spec: "Security and privacy").

Every path is relative to the folder and never leaves it, symlinks included. Files are written
atomically (a temporary file in the same folder, then a rename), and a write that a file's stamp
(modification time and size) guards never overwrites what the learner changed meanwhile, nor
brings back a file the learner deleted. Real files in a temp directory.
"""

import contextlib
import errno
import os
import stat
import threading
from collections.abc import Awaitable, Callable, Iterator
from functools import partial
from pathlib import Path, PurePosixPath
from types import TracebackType
from typing import Any, Literal

import anyio
import pytest

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.ports import notebook as ports
from vt_api.ports.notebook import (
    FileText,
    FolderStore,
    FolderStoreFactory,
    FolderUnavailableError,
    PathOutsideFolderError,
    Stamp,
)

OUTSIDE_TEXT = "not the learning folder's\n"
"""What the file next to the learning folder holds; the store must never change it."""


@pytest.fixture
def root(tmp_path: Path) -> Path:
    """The learning folder, empty."""
    folder = tmp_path / "learning"
    folder.mkdir()
    return folder


@pytest.fixture
def store(root: Path) -> FolderStore:
    return LocalFolderStore(root)


@pytest.fixture
def outside(tmp_path: Path, root: Path) -> Path:
    """A folder next to the learning folder, holding `secret.md`, and symlinks inside the
    learning folder that point into it: `link/` (the folder), `secret.md` (the file) and
    `dangling.md` (a file that does not exist yet)."""
    folder = tmp_path / "outside"
    folder.mkdir()
    (folder / "secret.md").write_text(OUTSIDE_TEXT, encoding="utf-8")
    (root / "link").symlink_to(folder, target_is_directory=True)
    (root / "secret.md").symlink_to(folder / "secret.md")
    (root / "dangling.md").symlink_to(folder / "dangling.md")
    return folder


def _put(root: Path, relative: str, data: bytes) -> Path:
    """A file the learner (or another app) wrote, byte for byte."""
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def _files(folder: Path) -> dict[str, str]:
    """Every file under `folder`, hidden ones too, by relative POSIX path, with its text."""
    return {
        path.relative_to(folder).as_posix(): path.read_text(encoding="utf-8")
        for path in sorted(folder.rglob("*"))
        if path.is_file()
    }


def _names(folder: Path) -> list[str]:
    """What `folder` holds directly, hidden entries too, sorted by name."""
    return sorted(entry.name for entry in folder.iterdir())


def _stamp(path: Path) -> Stamp:
    status = path.stat()
    return Stamp(mtime_ns=status.st_mtime_ns, size=status.st_size)


# ---------------------------------------------------------------- the store


def test_local_folder_store_is_a_folder_store_factory(root: Path) -> None:
    """The api wires `folders=LocalFolderStore`: the class makes a store for a folder."""
    factory: FolderStoreFactory = LocalFolderStore

    assert factory(root).root == root


def test_folder_unavailable_error_keeps_the_reason_apart() -> None:
    """`message` is a sentence for the learner; `reason` is the system's own words, for a status
    text that says more (Task 6: "could not be written (<reason>)"). Without a reason given, the
    message is all there is to say."""
    error = FolderUnavailableError(
        "The learning folder could not be written: No space left on device.",
        reason="No space left on device",
    )
    bare = FolderUnavailableError("The learning folder is gone.")

    assert isinstance(error, OSError)
    assert str(error) == error.message
    assert error.reason == "No space left on device"
    assert bare.reason == bare.message == "The learning folder is gone."


# ---------------------------------------------------------------- reading and writing


async def test_read_gives_the_text_and_its_stamp(root: Path, store: FolderStore) -> None:
    path = PurePosixPath("progress.md")
    text = "---\ntype: progress\n---\n¡Ánimo! Keep going 💪\n"

    assert await store.read(path) is None
    assert await store.read(PurePosixPath("sessions/2026-12-01-1530.md")) is None  # no folder

    await store.write(path, "an older version\n")
    await store.write(path, text)

    assert await store.read(path) == FileText(text=text, stamp=_stamp(root / "progress.md"))
    assert (root / "progress.md").read_bytes() == text.encode("utf-8")  # UTF-8, no BOM


async def test_write_is_atomic_and_creates_parents(
    root: Path, store: FolderStore, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A temporary file in the same folder, then `os.replace`: a reader (Obsidian, the
    learner's editor) never sees half a file. No temporary file remains."""
    replaced: list[tuple[Path, Path]] = []
    real_replace = os.replace

    def spy(source: str | os.PathLike[str], destination: str | os.PathLike[str]) -> None:
        replaced.append((Path(source), Path(destination)))
        real_replace(source, destination)

    monkeypatch.setattr(os, "replace", spy)

    await store.write(PurePosixPath("guides/a/b.md"), "# A guide\n")

    target = root / "guides" / "a" / "b.md"
    assert target.read_text(encoding="utf-8") == "# A guide\n"
    assert _files(root) == {"guides/a/b.md": "# A guide\n"}
    [(temporary, destination)] = replaced
    assert destination.resolve() == target.resolve()
    assert temporary.resolve().parent == target.resolve().parent
    assert temporary.resolve() != target.resolve()


@pytest.mark.parametrize(
    ("failure", "reason"),
    [
        (OSError(errno.ENOSPC, "No space left on device"), "No space left on device"),
        (OSError("The drive went away"), "The drive went away"),
    ],
    ids=["disk full", "no errno"],
)
async def test_a_failed_write_keeps_the_old_file(
    root: Path, store: FolderStore, monkeypatch: pytest.MonkeyPatch, failure: OSError, reason: str
) -> None:
    """The disk fills up at the rename: the learner's file is still whole, and no temporary
    file is left in their folder. The error's `reason` is the system's own words (or, when the
    error carries no errno, its text); its `message` is a sentence around them."""
    path = PurePosixPath("progress.md")
    await store.write(path, "my goals\n")

    def fail(_source: str | os.PathLike[str], _destination: str | os.PathLike[str]) -> None:
        raise failure

    monkeypatch.setattr(os, "replace", fail)

    with pytest.raises(FolderUnavailableError) as caught:
        await store.write(path, "the agent's version\n")

    assert caught.value.reason == reason
    assert reason in caught.value.message
    assert caught.value.message != reason
    assert _files(root) == {"progress.md": "my goals\n"}


async def test_read_drops_a_byte_order_mark(root: Path, store: FolderStore) -> None:
    """Some Windows editors start a file with a BOM. It must not hide the front matter, which
    has to open on the very first character."""
    path = _put(root, "progress.md", "﻿---\ntype: progress\n---\n# Mine\n".encode())

    read = await store.read(PurePosixPath("progress.md"))

    assert read == FileText(text="---\ntype: progress\n---\n# Mine\n", stamp=_stamp(path))


async def test_read_replaces_bytes_that_are_not_utf8(root: Path, store: FolderStore) -> None:
    """A note saved as Latin-1 by another app still reads; the odd byte becomes U+FFFD."""
    _put(root, "sessions/2026-12-01-1530.md", b"caf\xe9 con leche\n")

    read = await store.read(PurePosixPath("sessions/2026-12-01-1530.md"))

    assert read is not None
    assert read.text == "caf� con leche\n"


@pytest.mark.parametrize("method", ["write", "write_if_unchanged"])
async def test_write_replaces_lone_surrogates(root: Path, store: FolderStore, method: str) -> None:
    """Model JSON may carry a lone surrogate (`"\\ud800"`), which UTF-8 cannot encode. The write
    goes through with `?` in its place instead of crashing the Notes pass."""
    path = PurePosixPath("guides/grammar/past-simple.md")
    text = "Use \ud800 the past simple.\n"

    if method == "write":
        await store.write(path, text)
    else:
        assert await store.write_if_unchanged(path, text, None)

    assert (root / path).read_bytes().decode("utf-8") == "Use ? the past simple.\n"


# ---------------------------------------------------------------- writes guarded by a stamp


async def test_write_if_unchanged(root: Path, store: FolderStore) -> None:
    path = PurePosixPath("sessions/2026-12-01-1530.md")
    file = root / "sessions" / "2026-12-01-1530.md"

    # A new file: nothing expected, nothing there.
    assert await store.write_if_unchanged(path, "notes: pending\n", None)
    assert file.read_text(encoding="utf-8") == "notes: pending\n"

    # The stamp just read: the write goes through.
    first = await store.read(path)
    assert first is not None
    assert await store.write_if_unchanged(path, "notes: done\n", first.stamp)
    assert file.read_text(encoding="utf-8") == "notes: done\n"

    # Another write since (the learner's, a different size): the old stamp is refused.
    second = await store.read(path)
    assert second is not None
    await store.write(path, "notes: done\n\nMy own paragraph.\n")
    assert not await store.write_if_unchanged(path, "notes: done\ntitle: Interview\n", second.stamp)
    assert file.read_text(encoding="utf-8") == "notes: done\n\nMy own paragraph.\n"

    # Nothing expected, but the file exists: refused, untouched.
    assert not await store.write_if_unchanged(path, "notes: pending\n", None)
    assert file.read_text(encoding="utf-8") == "notes: done\n\nMy own paragraph.\n"
    assert _files(root) == {"sessions/2026-12-01-1530.md": "notes: done\n\nMy own paragraph.\n"}


async def test_write_if_unchanged_never_brings_a_deleted_file_back(
    root: Path, store: FolderStore
) -> None:
    """Anti-goal: "A deleted file comes back". The learner deletes a file between the agent's
    read and its write: the write is refused and the file stays gone."""
    path = PurePosixPath("exercises/past-simple-irregular.md")
    await store.write(path, "1. I ____ (go) home.\n")
    read = await store.read(path)
    assert read is not None

    (root / path).unlink()

    assert not await store.write_if_unchanged(path, "1. I went home. ✓\n", read.stamp)
    assert not (root / path).exists()


# ---------------------------------------------------------------- the folder's bounds


@pytest.mark.parametrize(
    "name",
    [
        "../x.md",
        "/etc/passwd",
        "guides/../progress.md",
        "link/secret.md",
        "secret.md",
        "dangling.md",
    ],
    ids=[
        "parent",
        "absolute",
        "a .. part",
        "inside a symlinked folder",
        "a symlinked file",
        "a symlink to a new file",
    ],
)
async def test_paths_cannot_escape(store: FolderStore, outside: Path, name: str) -> None:
    """Anti-goal: "Something is written outside the chosen folder". An absolute path, a `..`
    part, or a path that resolves outside the folder through a symlink is refused, and nothing
    outside changes."""
    path = PurePosixPath(name)
    # The absolute case writes to a file of the test's own, never to a real system file, should
    # the refusal ever break while running as root.
    target = PurePosixPath(outside / "secret.md") if path.is_absolute() else path

    with pytest.raises(PathOutsideFolderError):
        await store.read(path)
    with pytest.raises(PathOutsideFolderError):
        await store.write(target, "overwritten\n")
    with pytest.raises(PathOutsideFolderError):
        await store.write_if_unchanged(target, "overwritten\n", None)

    assert _files(outside) == {"secret.md": OUTSIDE_TEXT}
    assert not (outside.parent / "x.md").exists()


@pytest.mark.parametrize("name", ["..", "/etc", "guides/..", "link"])
async def test_list_cannot_escape(store: FolderStore, outside: Path, name: str) -> None:
    with pytest.raises(PathOutsideFolderError):
        await store.list(PurePosixPath(name), recursive=True)


@pytest.mark.parametrize("method", ["read", "write", "write_if_unchanged", "list"])
async def test_paths_are_resolved_only_in_the_worker_thread(
    root: Path, store: FolderStore, monkeypatch: pytest.MonkeyPatch, method: str
) -> None:
    """The folder may sit on a network share that hangs. `Path.resolve()` touches the disk (it
    follows links), so run on the event loop it would stall every open conversation, not only
    the note-taker. On the loop the store does only the textual checks (an absolute path, a `..`
    part, an empty file path); resolving and the containment check run in the worker thread,
    and `list` resolves its start folder there too."""
    _put(root, "sessions/2026-12-01-1530.md", b"notes: pending\n")
    loop_thread = threading.get_ident()
    threads: list[int] = []
    real_resolve = Path.resolve

    def recording(self: Path, strict: bool = False) -> Path:
        threads.append(threading.get_ident())
        return real_resolve(self, strict=strict)

    monkeypatch.setattr(Path, "resolve", recording)
    calls: dict[str, Callable[[], Awaitable[object]]] = {
        "read": partial(store.read, PurePosixPath("sessions/2026-12-01-1530.md")),
        "write": partial(store.write, PurePosixPath("guides/new.md"), "# New\n"),
        "write_if_unchanged": partial(
            store.write_if_unchanged, PurePosixPath("guides/new.md"), "# New\n", None
        ),
        "list": partial(store.list, PurePosixPath("sessions"), recursive=True),
    }

    await calls[method]()

    assert threads  # not vacuous: the containment check did resolve the path
    assert loop_thread not in threads


async def test_a_symlinked_learning_folder_is_used_as_is(tmp_path: Path) -> None:
    """The folder itself may be a symlink (a vault kept on another drive): only what resolves
    outside its real path is refused."""
    vault = tmp_path / "vault"
    vault.mkdir()
    link = tmp_path / "vault-link"
    link.symlink_to(vault, target_is_directory=True)
    store = LocalFolderStore(link)
    path = PurePosixPath("sessions/2026-12-01-1530.md")

    await store.ensure()
    await store.write(path, "notes: pending\n")

    assert _files(vault) == {"sessions/2026-12-01-1530.md": "notes: pending\n"}
    read = await store.read(path)
    assert read is not None
    assert read.text == "notes: pending\n"
    assert await store.list(PurePosixPath("sessions")) == [path]


# ---------------------------------------------------------------- ensure


async def test_ensure_creates_the_folder_and_leaves_nothing_behind(tmp_path: Path) -> None:
    """`mkdir -p`, then a write probe that is cleaned up: the learner's new folder is empty."""
    root = tmp_path / "home" / "learner" / "English notes"
    store = LocalFolderStore(root)

    await store.ensure()
    await store.ensure()  # an existing folder is fine

    assert root.is_dir()
    assert sorted(root.iterdir()) == []


@pytest.mark.skipif(os.geteuid() == 0, reason="root can write to a read-only folder")
@pytest.mark.parametrize(
    "missing", [False, True], ids=["read-only folder", "inside a read-only one"]
)
async def test_ensure_reports_unwritable_folder(tmp_path: Path, missing: bool) -> None:
    locked = tmp_path / "locked"
    locked.mkdir()
    root = locked / "notes" if missing else locked
    locked.chmod(0o555)
    try:
        with pytest.raises(FolderUnavailableError) as caught:
            await LocalFolderStore(root).ensure()
        left = sorted(locked.iterdir())
    finally:
        locked.chmod(0o755)

    assert caught.value.reason == os.strerror(errno.EACCES)
    assert caught.value.reason in caught.value.message
    assert left == []  # no probe left behind


async def test_ensure_reports_a_file_in_the_way(tmp_path: Path) -> None:
    """The saved path is a file, not a folder: the folder is unavailable, whoever runs the api."""
    root = tmp_path / "notes"
    root.write_text("not a folder\n", encoding="utf-8")

    with pytest.raises(FolderUnavailableError) as caught:
        await LocalFolderStore(root).ensure()

    assert caught.value.reason == os.strerror(errno.EEXIST)
    assert caught.value.reason in caught.value.message
    assert root.read_text(encoding="utf-8") == "not a folder\n"


# ---------------------------------------------------------------- listing


async def test_list_skips_dot_folders(root: Path, store: FolderStore) -> None:
    """The agent's `.tutor/` and Obsidian's `.obsidian/` are not learning material."""
    for relative in (
        ".tutor/state.json",
        ".obsidian/workspace.json",
        "guides/.trash/old.md",
        "guides/job/talking-about-experience.md",
        "progress.md",
        "sessions/2026-12-01-1530.md",
    ):
        _put(root, relative, b"x\n")

    listed = await store.list(PurePosixPath("."), recursive=True)

    assert PurePosixPath(".tutor/state.json") not in listed
    assert listed == [
        PurePosixPath("guides/job/talking-about-experience.md"),
        PurePosixPath("progress.md"),
        PurePosixPath("sessions/2026-12-01-1530.md"),
    ]


async def test_list_gives_markdown_and_json_files_sorted(root: Path, store: FolderStore) -> None:
    """Paths come back relative to the folder, as `read` takes them and `session_path` compares
    them (`sessions/…md`), not to the listed directory. A missing directory lists nothing."""
    for relative in (
        "sessions/2026-12-02-0900.md",
        "sessions/2026-12-01-1530.md",
        "sessions/draft.txt",
        "sessions/old/2025-01-01-0800.md",
        "progress.md",
        "picture.png",
        "data.json",
        ".tutor/state.json",
    ):
        _put(root, relative, b"x\n")

    assert await store.list(PurePosixPath(".")) == [
        PurePosixPath("data.json"),
        PurePosixPath("progress.md"),
    ]
    assert await store.list(PurePosixPath("sessions")) == [
        PurePosixPath("sessions/2026-12-01-1530.md"),
        PurePosixPath("sessions/2026-12-02-0900.md"),
    ]
    assert await store.list(PurePosixPath("sessions"), recursive=True) == [
        PurePosixPath("sessions/2026-12-01-1530.md"),
        PurePosixPath("sessions/2026-12-02-0900.md"),
        PurePosixPath("sessions/old/2025-01-01-0800.md"),
    ]
    assert await store.list(PurePosixPath(".tutor")) == [PurePosixPath(".tutor/state.json")]
    assert await store.list(PurePosixPath("exercises"), recursive=True) == []


async def test_list_leaves_out_links_that_lead_outside(
    root: Path, store: FolderStore, outside: Path
) -> None:
    """Ruling (Task 4): a file whose symlink leads out of the folder (or to a file that does not
    exist out there) is not listed, so nothing goes on to read it. A link to a file inside is
    listed. A temporary file an interrupted write left behind is not material either."""
    _put(root, "sessions/2026-12-01-1530.md", b"x\n")
    (root / "sessions" / "elsewhere.md").symlink_to(outside / "secret.md")
    (root / "sessions" / "latest.md").symlink_to(root / "sessions" / "2026-12-01-1530.md")
    _put(root, "sessions/.2026-12-02-0900.md.k2j3h4ab", b"half a no")

    listed = await store.list(PurePosixPath("."), recursive=True)

    # `secret.md`, `dangling.md` and the `link/` folder at the top lead outside too.
    assert listed == [
        PurePosixPath("sessions/2026-12-01-1530.md"),
        PurePosixPath("sessions/latest.md"),
    ]
    assert await store.list(PurePosixPath("sessions")) == listed


# ---------------------------------------------------------------- a folder that fails


def _self_link(root: Path, relative: str) -> Path:
    """A symlink that points at itself: opening or checking it fails ("Too many levels of
    symbolic links") whoever runs the tests, root included."""
    link = root / relative
    link.parent.mkdir(parents=True, exist_ok=True)
    link.symlink_to(link.name)
    return link


@contextlib.contextmanager
def _mode(path: Path, mode: int) -> Iterator[None]:
    """`path` with `mode` for the duration, then writable again so the temp dir can go."""
    path.chmod(mode)
    try:
        yield
    finally:
        path.chmod(0o755)


_NOT_AS_ROOT = pytest.mark.skipif(os.geteuid() == 0, reason="root ignores permissions")


@_NOT_AS_ROOT
@pytest.mark.parametrize("directory", ["sessions", "."])
@pytest.mark.parametrize("recursive", [False, True])
async def test_list_reports_a_folder_it_cannot_read(
    root: Path, store: FolderStore, directory: str, recursive: bool
) -> None:
    """A folder that exists but cannot be read (mode 0o000: the permissions changed) is not
    "no notes": `list` reports the folder unavailable, with the reason. The folder is left as
    it was."""
    _put(root, "sessions/2026-12-01-1530.md", b"notes: pending\n")
    locked = root / directory

    with _mode(locked, 0o000), pytest.raises(FolderUnavailableError) as caught:
        await store.list(PurePosixPath(directory), recursive=recursive)

    assert caught.value.reason == os.strerror(errno.EACCES)
    assert caught.value.reason in caught.value.message
    assert _files(root) == {"sessions/2026-12-01-1530.md": "notes: pending\n"}


@_NOT_AS_ROOT
async def test_list_skips_a_subfolder_it_cannot_read(root: Path, store: FolderStore) -> None:
    """Only the folder asked for must be readable: a subfolder that cannot be read is skipped,
    and the rest of the walk still lists everything else."""
    for relative in (
        "guides/grammar/past-simple.md",
        "guides/job/interviews.md",
        "progress.md",
        "sessions/2026-12-01-1530.md",
    ):
        _put(root, relative, b"x\n")

    with _mode(root / "guides" / "job", 0o000), _mode(root / "sessions", 0o000):
        everything = await store.list(PurePosixPath("."), recursive=True)
        guides = await store.list(PurePosixPath("guides"), recursive=True)
        top = await store.list(PurePosixPath("."))

    assert everything == [
        PurePosixPath("guides/grammar/past-simple.md"),
        PurePosixPath("progress.md"),
    ]
    assert guides == [PurePosixPath("guides/grammar/past-simple.md")]
    assert top == [PurePosixPath("progress.md")]


async def test_list_of_a_file_or_a_missing_folder_is_empty(root: Path, store: FolderStore) -> None:
    """Only a folder that exists and cannot be read is reported: a missing one, or a file where
    the folder would be, lists nothing."""
    _put(root, "exercises", b"my own file\n")

    assert await store.list(PurePosixPath("exercises"), recursive=True) == []
    assert await store.list(PurePosixPath("guides/job"), recursive=True) == []
    assert await store.list(PurePosixPath("exercises/sub")) == []


@pytest.mark.parametrize(
    ("case", "reason"),
    [
        ("a link to itself", errno.ELOOP),
        ("a folder where the file goes", errno.EISDIR),
        pytest.param("a file nobody may read", errno.EACCES, marks=_NOT_AS_ROOT),
    ],
)
async def test_a_file_that_cannot_be_read_makes_the_folder_unavailable(
    root: Path, store: FolderStore, case: str, reason: int
) -> None:
    """Ruling (Task 4): anything but "not there" surfaces as `FolderUnavailableError`, an
    `OSError` whose message keeps the reason, so the caller can report it (and Task 6 can fall
    back to `VT_NOTES_DIR`). The file is left as it was."""
    path = PurePosixPath("progress.md")
    file = root / "progress.md"
    if case == "a link to itself":
        _self_link(root, "progress.md")
    elif case == "a folder where the file goes":
        file.mkdir()
    else:
        _put(root, "progress.md", b"# My goals\n").chmod(0o000)

    try:
        with pytest.raises(FolderUnavailableError) as caught:
            await store.read(path)
    finally:
        if file.is_file():
            file.chmod(0o644)

    assert isinstance(caught.value, OSError)
    assert caught.value.reason == os.strerror(reason)
    assert caught.value.reason in caught.value.message
    assert str(caught.value) == caught.value.message
    if case == "a file nobody may read":
        assert file.read_bytes() == b"# My goals\n"


@pytest.mark.parametrize(
    ("case", "reason"),
    [
        ("a link to itself", errno.ELOOP),
        pytest.param("a folder nobody may enter", errno.EACCES, marks=_NOT_AS_ROOT),
    ],
)
async def test_a_guarded_write_that_cannot_check_the_file_makes_the_folder_unavailable(
    root: Path, store: FolderStore, case: str, reason: int
) -> None:
    """`write_if_unchanged` cannot tell whether the learner changed the file: it writes nothing
    and reports the folder unavailable, rather than guessing either way."""
    path = PurePosixPath("sessions/2026-12-01-1530.md")
    sessions = root / "sessions"
    locked: contextlib.AbstractContextManager[None]
    if case == "a link to itself":
        _self_link(root, "sessions/2026-12-01-1530.md")
        locked = contextlib.nullcontext()
    else:
        _put(root, "sessions/2026-12-01-1530.md", b"notes: pending\n")
        locked = _mode(sessions, 0o600)  # listable, but nothing inside can be reached

    with locked, pytest.raises(FolderUnavailableError) as caught:
        await store.write_if_unchanged(path, "notes: done\n", None)

    assert caught.value.reason == os.strerror(reason)
    assert caught.value.reason in caught.value.message
    if case == "a link to itself":
        assert (sessions / "2026-12-01-1530.md").is_symlink()
        assert _names(sessions) == ["2026-12-01-1530.md"]
    else:
        assert _files(root) == {"sessions/2026-12-01-1530.md": "notes: pending\n"}


@pytest.mark.parametrize(
    ("case", "reason"),
    [
        ("a file where a folder goes", errno.ENOTDIR),
        pytest.param("a read-only folder", errno.EACCES, marks=_NOT_AS_ROOT),
    ],
)
async def test_a_write_that_fails_makes_the_folder_unavailable(
    root: Path, store: FolderStore, case: str, reason: int
) -> None:
    """The learner made a file called `guides`, or a folder read-only: the write reports the
    folder unavailable, with the reason, and leaves no temporary file behind."""
    locked: contextlib.AbstractContextManager[None]
    if case == "a file where a folder goes":
        _put(root, "guides", b"my own file\n")
        path = PurePosixPath("guides/grammar/past-simple.md")
        locked = contextlib.nullcontext()
        expected = {"guides": "my own file\n"}
    else:
        _put(root, "exercises/past-simple-irregular.md", b"1. I ____ (go) home.\n")
        path = PurePosixPath("exercises/articles.md")
        locked = _mode(root / "exercises", 0o555)
        expected = {"exercises/past-simple-irregular.md": "1. I ____ (go) home.\n"}

    with locked:
        with pytest.raises(FolderUnavailableError) as written:
            await store.write(path, "1. ____ apple a day.\n")
        with pytest.raises(FolderUnavailableError) as guarded:
            await store.write_if_unchanged(path, "1. ____ apple a day.\n", None)

    for caught in (written, guarded):
        assert caught.value.reason == os.strerror(reason)
        assert caught.value.reason in caught.value.message
    assert _files(root) == expected


# ---------------------------------------------------------------- never outside, deeper


async def test_a_new_folder_under_a_link_is_never_created_outside(
    root: Path, store: FolderStore, outside: Path
) -> None:
    """Anti-goal: "Something is written outside the chosen folder". A path that goes through a
    linked folder into folders that do not exist yet is refused before any folder is made: not
    under `link/` (a link to a real folder outside), nor under `drafts/` (a link to a folder
    outside that does not exist yet)."""
    (root / "drafts").symlink_to(outside / "missing", target_is_directory=True)

    for name in ("link/new/deeper.md", "drafts/a.md", "drafts/b/c.md"):
        path = PurePosixPath(name)
        with pytest.raises(PathOutsideFolderError):
            await store.write(path, "overwritten\n")
        with pytest.raises(PathOutsideFolderError):
            await store.write_if_unchanged(path, "overwritten\n", None)
        with pytest.raises(PathOutsideFolderError):
            await store.list(path.parent, recursive=True)

    assert _names(outside) == ["secret.md"]


@pytest.mark.parametrize("method", ["write", "write_if_unchanged"])
async def test_a_folder_linked_in_before_the_write_lands_is_not_written_through(
    root: Path,
    store: FolderStore,
    outside: Path,
    monkeypatch: pytest.MonkeyPatch,
    method: str,
) -> None:
    """Anti-goal: "Something is written outside the chosen folder". The path is checked, and the
    write then waits for a worker thread. Meanwhile `guides/` appears as a link to a folder
    outside (another app, a sync tool, a script of the learner's). Where the file lands must be
    checked when it lands: the write is refused and nothing reaches the folder outside."""
    real_run_sync = anyio.to_thread.run_sync
    linked: list[Path] = []

    async def link_first(function: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        if not linked:
            (root / "guides").symlink_to(outside, target_is_directory=True)
            linked.append(root / "guides")
        return await real_run_sync(function, *args, **kwargs)

    monkeypatch.setattr(anyio.to_thread, "run_sync", link_first)
    path = PurePosixPath("guides/grammar/past-simple.md")
    write: Callable[[], Awaitable[object]] = (
        partial(store.write, path, "# Past simple\n")
        if method == "write"
        else partial(store.write_if_unchanged, path, "# Past simple\n", None)
    )

    with pytest.raises(PathOutsideFolderError):
        await write()

    assert linked  # the link did appear between the check and the write
    assert _names(outside) == ["secret.md"]
    assert _files(outside) == {"secret.md": OUTSIDE_TEXT}


@pytest.mark.parametrize("name", [".", ""])
async def test_the_folder_itself_is_never_written_from_beside_it(
    root: Path, store: FolderStore, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    """Anti-goal: "Something is written outside the chosen folder". `.` is the folder itself,
    whose parent is outside it: a write there must not put a temporary file beside the learning
    folder, even for a moment. It fails, and the folder's parent is as it was."""
    renamed: list[Path] = []
    real_replace = os.replace

    def spy(source: str | os.PathLike[str], destination: str | os.PathLike[str]) -> None:
        renamed.append(Path(source))
        real_replace(source, destination)

    monkeypatch.setattr(os, "replace", spy)

    with pytest.raises((PathOutsideFolderError, FolderUnavailableError)):
        await store.write(PurePosixPath(name), "x\n")

    assert [source.name for source in renamed if source.parent != root] == []
    assert _names(tmp_path) == ["learning"]
    assert _files(root) == {}


@pytest.mark.parametrize(
    "name",
    [
        "..\\..\\x.md",
        "guides\\..\\..\\x.md",
        "C:\\Windows\\x.md",
        "C:/Users/learner/x.md",
        "\\\\server\\share\\x.md",
    ],
)
async def test_windows_style_names_stay_inside(
    root: Path, store: FolderStore, tmp_path: Path, name: str
) -> None:
    """On the api's Linux host a backslash is part of a file name, not a separator, and `C:` is
    an ordinary folder name. Whatever such a path becomes (a file with an odd name, or a
    refusal), it stays inside the learning folder."""
    with contextlib.suppress(PathOutsideFolderError):
        await store.write(PurePosixPath(name), "x\n")

    assert _names(tmp_path) == ["learning"]
    assert list(_files(root).values()) in ([], ["x\n"])


# ---------------------------------------------------------------- the learner, at the same time


async def test_a_same_size_edit_is_still_seen(root: Path, store: FolderStore) -> None:
    """The learner fixes a typo ("teh" → "the"): same size, a later modification time. The
    agent's write guarded by the stamp it read before is refused."""
    path = PurePosixPath("progress.md")
    file = _put(root, "progress.md", b"# My goals\n- teh interview\n")
    read = await store.read(path)
    assert read is not None

    file.write_bytes(b"# My goals\n- the interview\n")
    os.utime(file, ns=(read.stamp.mtime_ns, read.stamp.mtime_ns + 1_000_000_000))

    assert not await store.write_if_unchanged(path, read.text + "- Phrasal verbs\n", read.stamp)
    assert file.read_bytes() == b"# My goals\n- the interview\n"


class _ThenTheLearnerSaves:
    """A file opened for reading that, once the reader is done with it, lets `save` run: the
    learner's editor saving the file right after the agent read it."""

    def __init__(self, file: Any, save: Callable[[], None]) -> None:
        self._file = file
        self._save = save

    def __enter__(self) -> Any:
        return self._file.__enter__()

    def __exit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self._file.__exit__(kind, error, traceback)
        self._save()

    def close(self) -> None:
        self._file.close()
        self._save()

    def __getattr__(self, name: str) -> Any:
        return getattr(self._file, name)


async def test_the_stamp_read_never_belongs_to_a_newer_version(
    root: Path, store: FolderStore, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Anti-goal: "The learner's edits get overwritten". Obsidian saves `progress.md` just as
    the agent finishes reading it. The stamp `read` gives must be the read text's (or older),
    never the learner's new version's: otherwise the agent's change to the old text, guarded by
    that stamp, goes through and replaces what the learner just wrote."""
    path = PurePosixPath("progress.md")
    file = _put(root, "progress.md", b"---\ngoals: [Phrasal verbs]\n---\n")
    learners = "---\ngoals: [Phrasal verbs, Job interview]\n---\n"
    saved: list[str] = []

    def learner_saves() -> None:
        if not saved:
            saved.append(learners)
            with open(file, "w", encoding="utf-8") as handle:  # noqa: PTH123 - not Path.open
                handle.write(learners)

    real_open = Path.open

    def open_then_save(self: Path, mode: str = "r", *args: Any, **kwargs: Any) -> Any:
        handle = real_open(self, mode, *args, **kwargs)
        if "r" in mode and "+" not in mode and self.resolve() == file.resolve():
            return _ThenTheLearnerSaves(handle, learner_saves)
        return handle

    monkeypatch.setattr(Path, "open", open_then_save)

    read = await store.read(path)

    assert saved  # the learner saved while the agent was reading
    assert read is not None
    await store.write_if_unchanged(path, read.text + "focus: articles\n", read.stamp)
    assert file.read_text(encoding="utf-8").startswith(learners)


# ---------------------------------------------------------------- names a person uses


@pytest.fixture
def usual_umask() -> Iterator[None]:
    previous = os.umask(0o022)
    try:
        yield
    finally:
        os.umask(previous)


@pytest.mark.usefixtures("usual_umask")
async def test_written_files_get_the_learners_usual_permissions(
    root: Path, store: FolderStore
) -> None:
    """The folder is the learner's, opened by their editor, sync tool or backup. A new file gets
    what any new file gets (0644 under the usual umask, as the folders the store makes do), and
    a rewritten file keeps its own permissions: not the temporary file's private 0600."""
    session = PurePosixPath("sessions/2026-12-01-1530.md")
    await store.write(session, "notes: pending\n")
    mine = _put(root, "progress.md", b"# My goals\n")
    mine.chmod(0o664)
    read = await store.read(PurePosixPath("progress.md"))
    assert read is not None

    assert await store.write_if_unchanged(
        PurePosixPath("progress.md"), "# My goals\n- Interviews\n", read.stamp
    )

    assert stat.S_IMODE((root / "sessions").stat().st_mode) == 0o755
    assert stat.S_IMODE((root / session).stat().st_mode) == 0o644
    assert stat.S_IMODE(mine.stat().st_mode) == 0o664


async def test_spaces_and_accents_in_folder_and_file_names(tmp_path: Path) -> None:
    """A Spanish speaker's folder and a learner-made guide: spaces, accents, `ñ`, parentheses."""
    root = tmp_path / "Mis notas" / "Inglés con Ñoño"
    store = LocalFolderStore(root)
    path = PurePosixPath("guides/gramática/pasado simple (irregular).md")
    text = "# Pasado simple\n¿Qué hiciste ayer?\n"

    await store.ensure()
    await store.write(path, "# Borrador\n")
    read = await store.read(path)
    assert read is not None
    assert await store.write_if_unchanged(path, text, read.stamp)

    assert await store.list(PurePosixPath("guides"), recursive=True) == [path]
    assert await store.list(PurePosixPath("guides/gramática")) == [path]
    assert _files(root) == {"guides/gramática/pasado simple (irregular).md": text}


async def test_a_relative_folder_is_taken_from_where_the_api_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`just dev-api` sets `VT_NOTES_DIR=data/notes`, relative to the working directory: paths
    still come back relative to the folder, and the bounds still hold."""
    monkeypatch.chdir(tmp_path)
    store = LocalFolderStore(Path("data/notes"))
    path = PurePosixPath("sessions/2026-12-01-1530.md")

    await store.ensure()
    await store.write(path, "notes: pending\n")

    assert await store.list(PurePosixPath("."), recursive=True) == [path]
    read = await store.read(path)
    assert read is not None
    assert read.text == "notes: pending\n"
    with pytest.raises(PathOutsideFolderError):
        await store.write(PurePosixPath("../escaped.md"), "x\n")
    assert _files(tmp_path) == {"data/notes/sessions/2026-12-01-1530.md": "notes: pending\n"}


# ---------------------------------------------------------------- the library: scan
#
# Library Task 2 (spec: "API" → "The read cache", "Concurrency and the agent's records"). The
# library's tree, panel and search see the folder through one `scan`: paths with their stamps in
# one walk. Renames, new folders and deletions (to `.trash/`) go through the store too, so the
# UI never touches the disk and nothing can lead outside the folder.


def _entry(root: Path, relative: str, kind: Literal["file", "folder"]) -> ports.Entry:
    """What `scan` gives for `relative`: its path, its kind and its stamp on disk now."""
    return ports.Entry(path=PurePosixPath(relative), kind=kind, stamp=_stamp(root / relative))


async def test_scan_lists_folders_and_notes(root: Path, store: FolderStore, outside: Path) -> None:
    """Every folder and every `.md` and `.json` file, each with its stamp (a folder's own mtime
    and size), relative to the learning folder and sorted by path. Dot-entries are not the
    learner's material (`.tutor/`, `.trash/`, `.obsidian/`, a temporary file an interrupted write
    left), other files are not notes, and a link leading out of the folder (`link/`, `secret.md`
    and `dangling.md` at the top, and the two below) is never listed, so nothing goes on to read
    it. `recursive=False` lists one level; a missing folder lists nothing."""
    for relative in (
        "progress.md",
        "data.json",
        "picture.png",
        "sessions/2026-12-01-1530.md",
        "sessions/.2026-12-02-0900.md.k2j3h4ab",
        "guides/grammar/past-simple.md",
        "guides/.drafts/idea.md",
        ".tutor/state.json",
        ".trash/notes/a.md",
        ".obsidian/workspace.json",
    ):
        _put(root, relative, b"x\n")
    (root / "exercises").mkdir()  # empty, and still a folder of the tree
    (root / "guides" / "elsewhere").symlink_to(outside, target_is_directory=True)
    (root / "sessions" / "secret.md").symlink_to(outside / "secret.md")

    everything = await store.scan()
    top = await store.scan(recursive=False)
    guides = await store.scan(PurePosixPath("guides"))
    guides_top = await store.scan(PurePosixPath("guides"), recursive=False)

    assert everything == [
        _entry(root, "data.json", "file"),
        _entry(root, "exercises", "folder"),
        _entry(root, "guides", "folder"),
        _entry(root, "guides/grammar", "folder"),
        _entry(root, "guides/grammar/past-simple.md", "file"),
        _entry(root, "progress.md", "file"),
        _entry(root, "sessions", "folder"),
        _entry(root, "sessions/2026-12-01-1530.md", "file"),
    ]
    assert await store.scan(PurePosixPath("."), recursive=True) == everything
    assert top == [
        _entry(root, "data.json", "file"),
        _entry(root, "exercises", "folder"),
        _entry(root, "guides", "folder"),
        _entry(root, "progress.md", "file"),
        _entry(root, "sessions", "folder"),
    ]
    assert guides == [
        _entry(root, "guides/grammar", "folder"),
        _entry(root, "guides/grammar/past-simple.md", "file"),
    ]
    assert guides_top == [_entry(root, "guides/grammar", "folder")]
    assert await store.scan(PurePosixPath("exercises")) == []
    assert await store.scan(PurePosixPath("vocabulary/food")) == []


@pytest.mark.parametrize("name", ["..", "/etc", "guides/..", "link"])
async def test_scan_cannot_escape(store: FolderStore, outside: Path, name: str) -> None:
    with pytest.raises(PathOutsideFolderError):
        await store.scan(PurePosixPath(name))


@_NOT_AS_ROOT
@pytest.mark.parametrize("directory", ["sessions", "."])
@pytest.mark.parametrize("recursive", [False, True])
async def test_scan_reports_a_folder_it_cannot_read(
    root: Path, store: FolderStore, directory: str, recursive: bool
) -> None:
    """As for `list`: a folder that exists but cannot be read is not "no notes". The Settings
    status counts pending notes through the scan, and must report the folder, not show 0."""
    _put(root, "sessions/2026-12-01-1530.md", b"notes: pending\n")

    with _mode(root / directory, 0o000), pytest.raises(FolderUnavailableError) as caught:
        await store.scan(PurePosixPath(directory), recursive=recursive)

    assert caught.value.reason == os.strerror(errno.EACCES)
    assert caught.value.reason in caught.value.message
    assert _files(root) == {"sessions/2026-12-01-1530.md": "notes: pending\n"}


# ---------------------------------------------------------------- the library: new folders


async def test_make_folder(root: Path, store: FolderStore, outside: Path) -> None:
    """A new folder, with the folders it needs on the way (`mkdir -p`). An entry already there,
    folder or file, is refused with `EntryExistsError` ("<path> already exists.") and left as it
    was. A folder under a link leading out is never made."""
    await store.make_folder(PurePosixPath("guides/vocabulary/food"))

    assert (root / "guides" / "vocabulary" / "food").is_dir()
    assert _names(root / "guides" / "vocabulary" / "food") == []

    with pytest.raises(ports.EntryExistsError) as caught:
        await store.make_folder(PurePosixPath("guides/vocabulary/food"))

    assert str(caught.value) == "guides/vocabulary/food already exists."

    _put(root, "notes.md", b"my notes\n")
    with pytest.raises(ports.EntryExistsError):
        await store.make_folder(PurePosixPath("notes.md"))
    assert (root / "notes.md").read_bytes() == b"my notes\n"

    with pytest.raises(PathOutsideFolderError):
        await store.make_folder(PurePosixPath("link/new"))
    assert _names(outside) == ["secret.md"]


# ---------------------------------------------------------------- the library: moves


async def test_move(root: Path, store: FolderStore) -> None:
    """A rename, a move into another folder, and a folder moved with everything in it."""
    _put(root, "notes/a.md", b"# A\n")
    _put(root, "guides/job/interviews.md", b"# Interviews\n")
    _put(root, "guides/job/cv/tips.md", b"# Tips\n")
    (root / "archive").mkdir()

    await store.move(PurePosixPath("notes/a.md"), PurePosixPath("notes/b.md"))
    await store.move(PurePosixPath("notes/b.md"), PurePosixPath("archive/b.md"))
    await store.move(PurePosixPath("guides/job"), PurePosixPath("guides/work"))

    assert _files(root) == {
        "archive/b.md": "# A\n",
        "guides/work/interviews.md": "# Interviews\n",
        "guides/work/cv/tips.md": "# Tips\n",
    }
    assert _names(root / "notes") == []
    assert _names(root / "guides") == ["work"]


async def test_move_of_a_missing_entry(root: Path, store: FolderStore) -> None:
    """The learner deleted it in Obsidian a moment ago: `EntryMissingError` ("<path> does not
    exist."), and nothing appears at the target."""
    _put(root, "notes/a.md", b"# A\n")

    with pytest.raises(ports.EntryMissingError) as caught:
        await store.move(PurePosixPath("notes/gone.md"), PurePosixPath("notes/b.md"))

    assert str(caught.value) == "notes/gone.md does not exist."
    assert _names(root / "notes") == ["a.md"]


@pytest.mark.parametrize(
    ("source", "target"),
    [
        ("notes/a.md", "notes/b.md"),
        ("notes/a.md", "guides"),
        ("guides/job", "exercises"),
        ("guides/job", "notes/b.md"),
    ],
    ids=[
        "a file onto a file",
        "a file onto a folder",
        "a folder onto an empty folder",
        "a folder onto a file",
    ],
)
async def test_move_never_overwrites(
    root: Path, store: FolderStore, source: str, target: str
) -> None:
    """Anti-goal: "Text the learner typed is lost". A move onto an existing entry is refused
    with `EntryExistsError`, and both are left as they were. `rename(2)` alone would replace a
    file, and an empty folder, without a word."""
    _put(root, "notes/a.md", b"# A\n")
    _put(root, "notes/b.md", b"# B, the learner's\n")
    _put(root, "guides/job/interviews.md", b"# Interviews\n")
    (root / "exercises").mkdir()
    before = _files(root)

    with pytest.raises(ports.EntryExistsError) as caught:
        await store.move(PurePosixPath(source), PurePosixPath(target))

    assert str(caught.value) == f"{target} already exists."
    assert _files(root) == before
    assert _names(root) == ["exercises", "guides", "notes"]
    assert _names(root / "exercises") == []


@pytest.mark.parametrize(
    ("source", "target"),
    [
        ("notes/a.md", "link/a.md"),
        ("secret.md", "notes/secret.md"),
        ("link", "notes/link"),
    ],
    ids=[
        "into a linked folder",
        "a link to a file outside",
        "a linked folder",
    ],
)
async def test_move_never_leads_outside(
    root: Path, store: FolderStore, outside: Path, source: str, target: str
) -> None:
    """Anti-goal: "Something outside the folder can be read or written through the library
    api". Both ends are checked where the move happens: a target through a symlinked folder, or
    a source that is a link leading out, is refused with `PathOutsideFolderError`, and nothing
    moves, inside or outside."""
    _put(root, "notes/a.md", b"# A\n")
    inside = _names(root)

    with pytest.raises(PathOutsideFolderError):
        await store.move(PurePosixPath(source), PurePosixPath(target))

    assert _files(outside) == {"secret.md": OUTSIDE_TEXT}
    assert _names(root) == inside
    assert _names(root / "notes") == ["a.md"]


# ---------------------------------------------------------------- the library: trash


async def test_trash(root: Path, store: FolderStore) -> None:
    """Deleting moves the entry to `.trash/<its path>`, as Obsidian does: nothing is ever erased.
    A path already in the trash gets ` 2`, then ` 3`, before the file's extension (at the end of
    a folder's name). A folder goes with everything in it, and the folder a deleted file was in
    stays. `trash` answers where the entry went."""
    _put(root, "notes/a.md", b"first\n")
    first = await store.trash(PurePosixPath("notes/a.md"))
    _put(root, "notes/a.md", b"second\n")
    second = await store.trash(PurePosixPath("notes/a.md"))
    _put(root, "notes/a.md", b"third\n")
    third = await store.trash(PurePosixPath("notes/a.md"))
    _put(root, "guides/job/interviews.md", b"# Interviews\n")
    _put(root, "guides/job/cv/tips.md", b"# Tips\n")
    folder = await store.trash(PurePosixPath("guides/job"))
    _put(root, "guides/job/new.md", b"# New\n")
    folder_again = await store.trash(PurePosixPath("guides/job"))

    assert [first, second, third] == [
        PurePosixPath(".trash/notes/a.md"),
        PurePosixPath(".trash/notes/a 2.md"),
        PurePosixPath(".trash/notes/a 3.md"),
    ]
    assert folder == PurePosixPath(".trash/guides/job")
    assert folder_again == PurePosixPath(".trash/guides/job 2")
    assert _files(root) == {
        ".trash/notes/a.md": "first\n",
        ".trash/notes/a 2.md": "second\n",
        ".trash/notes/a 3.md": "third\n",
        ".trash/guides/job/interviews.md": "# Interviews\n",
        ".trash/guides/job/cv/tips.md": "# Tips\n",
        ".trash/guides/job 2/new.md": "# New\n",
    }
    assert _names(root / "notes") == []
    assert _names(root / "guides") == []


async def test_trash_of_a_missing_entry(root: Path, store: FolderStore) -> None:
    """`EntryMissingError` ("<path> does not exist."), and the folder is left as it was: no
    `.trash/` made for nothing."""
    _put(root, "notes/a.md", b"# A\n")

    with pytest.raises(ports.EntryMissingError) as caught:
        await store.trash(PurePosixPath("notes/gone.md"))

    assert str(caught.value) == "notes/gone.md does not exist."
    assert _names(root) == ["notes"]
    assert _files(root) == {"notes/a.md": "# A\n"}


@pytest.mark.parametrize("name", ["secret.md", "link", "link/secret.md"])
async def test_trash_never_leads_outside(
    root: Path, store: FolderStore, outside: Path, name: str
) -> None:
    """A link leading out of the folder, or a path through one, is refused with
    `PathOutsideFolderError`; nothing outside moves."""
    inside = _names(root)

    with pytest.raises(PathOutsideFolderError):
        await store.trash(PurePosixPath(name))

    assert _files(outside) == {"secret.md": OUTSIDE_TEXT}
    assert _names(root) == inside


async def test_trash_never_moves_a_note_out_through_a_linked_trash(
    root: Path, store: FolderStore, outside: Path
) -> None:
    """`.trash` itself is a link to a folder outside (made by hand, or by a sync tool): the
    trash target is checked too, so the note is not moved out of the learning folder."""
    _put(root, "notes/a.md", b"# A\n")
    (root / ".trash").symlink_to(outside, target_is_directory=True)

    with pytest.raises(PathOutsideFolderError):
        await store.trash(PurePosixPath("notes/a.md"))

    assert (root / "notes" / "a.md").read_bytes() == b"# A\n"
    assert _names(outside) == ["secret.md"]


@pytest.mark.parametrize("method", ["scan", "make_folder", "move", "trash"])
async def test_the_library_operations_resolve_paths_only_in_the_worker_thread(
    root: Path, store: FolderStore, monkeypatch: pytest.MonkeyPatch, method: str
) -> None:
    """As for reading and writing: the folder may sit on a network share that hangs, so links
    are followed (`Path.resolve()`) only in the worker thread, never on the event loop that
    every open conversation shares."""
    _put(root, "notes/a.md", b"# A\n")
    loop_thread = threading.get_ident()
    threads: list[int] = []
    real_resolve = Path.resolve

    def recording(self: Path, strict: bool = False) -> Path:
        threads.append(threading.get_ident())
        return real_resolve(self, strict=strict)

    monkeypatch.setattr(Path, "resolve", recording)
    calls: dict[str, Callable[[], Awaitable[object]]] = {
        "scan": partial(store.scan, PurePosixPath(), recursive=True),
        "make_folder": partial(store.make_folder, PurePosixPath("guides/new")),
        "move": partial(store.move, PurePosixPath("notes/a.md"), PurePosixPath("notes/b.md")),
        "trash": partial(store.trash, PurePosixPath("notes/a.md")),
    }

    await calls[method]()

    assert threads  # not vacuous: the containment check did resolve the path
    assert loop_thread not in threads


# ---------------------------------------------------------------- the library: audit
#
# Library Task 2, audit: links that stay inside the folder, folders that cannot be read, and the
# moves and deletions no button in the library should be able to make go wrong.


async def test_scan_skips_links_that_lead_nowhere(root: Path, store: FolderStore) -> None:
    """A link inside the folder to a note or a folder that is gone (deleted, or on a drive not
    mounted now), and a link to itself, are no entries: `scan` leaves them out and goes on, so
    the tree never shows something that cannot be opened, and nothing goes on to read it."""
    _put(root, "notes/a.md", b"# A\n")
    (root / "notes" / "gone.md").symlink_to(root / "notes" / "deleted.md")
    (root / "notes" / "gone-folder").symlink_to(root / "old", target_is_directory=True)
    _self_link(root, "notes/loop.md")
    _self_link(root, "notes/loop-folder")

    assert await store.scan() == [
        _entry(root, "notes", "folder"),
        _entry(root, "notes/a.md", "file"),
    ]
    assert await store.scan(PurePosixPath("notes"), recursive=False) == [
        _entry(root, "notes/a.md", "file")
    ]


async def test_scan_lists_a_linked_folder_inside_once(root: Path, store: FolderStore) -> None:
    """A link to a folder inside the learning folder (`shortcut/` → `notes/`, or `notes/up/` →
    the learning folder itself) is listed as the folder it is, but is not walked: its notes are
    listed once, where they are, never again through the link, and a link back up never makes
    the walk go round forever. A link to a note inside is a note (as for `list`)."""
    _put(root, "notes/a.md", b"# A\n")
    (root / "shortcut").symlink_to(root / "notes", target_is_directory=True)
    (root / "notes" / "up").symlink_to(root, target_is_directory=True)
    (root / "latest.md").symlink_to(root / "notes" / "a.md")

    scanned = await store.scan()

    assert scanned == [
        _entry(root, "latest.md", "file"),
        _entry(root, "notes", "folder"),
        _entry(root, "notes/a.md", "file"),
        _entry(root, "notes/up", "folder"),
        _entry(root, "shortcut", "folder"),
    ]


@_NOT_AS_ROOT
async def test_scan_skips_a_subfolder_it_cannot_read(root: Path, store: FolderStore) -> None:
    """As for `list`: only the folder asked for must be readable. A subfolder that cannot be read
    is still a folder of the tree (it is there, and its stamp can be taken), but what it holds is
    not listed, and the rest of the walk lists everything else: one locked folder does not make
    the whole library unreadable."""
    for relative in (
        "guides/grammar/past-simple.md",
        "guides/job/interviews.md",
        "progress.md",
        "sessions/2026-12-01-1530.md",
    ):
        _put(root, relative, b"x\n")

    with _mode(root / "guides" / "job", 0o000), _mode(root / "sessions", 0o000):
        everything = await store.scan()
        guides = await store.scan(PurePosixPath("guides"))
        expected_everything = [
            _entry(root, "guides", "folder"),
            _entry(root, "guides/grammar", "folder"),
            _entry(root, "guides/grammar/past-simple.md", "file"),
            _entry(root, "guides/job", "folder"),
            _entry(root, "progress.md", "file"),
            _entry(root, "sessions", "folder"),
        ]

    assert everything == expected_everything
    assert guides == expected_everything[1:4]


async def test_scan_of_a_file_lists_nothing(root: Path, store: FolderStore) -> None:
    """As for `list`: a file where the folder would be (or under it) lists nothing, and is no
    error. A folder whose name ends in `.md` is a folder, never a note to read."""
    _put(root, "exercises", b"my own file\n")
    _put(root, "progress.md", b"# Goals\n")
    _put(root, "archive.md/old.md", b"# Old\n")

    assert await store.scan(PurePosixPath("exercises")) == []
    assert await store.scan(PurePosixPath("exercises/sub"), recursive=False) == []
    assert await store.scan(PurePosixPath("progress.md")) == []
    assert await store.scan(PurePosixPath("archive.md")) == [
        _entry(root, "archive.md/old.md", "file")
    ]
    assert _entry(root, "archive.md", "folder") in await store.scan()


@pytest.mark.parametrize("name", ["notes/a.md", "notes"])
async def test_a_move_onto_itself_is_refused(root: Path, store: FolderStore, name: str) -> None:
    """A rename that keeps the name: the target is there (it is the source), so the move is
    refused with `EntryExistsError` (the api's 409) and nothing changes."""
    _put(root, "notes/a.md", b"# A\n")

    with pytest.raises(ports.EntryExistsError):
        await store.move(PurePosixPath(name), PurePosixPath(name))

    assert _files(root) == {"notes/a.md": "# A\n"}


@pytest.mark.parametrize("target", ["guides/job/inner", "guides/job/inner/deeper"])
async def test_a_folder_is_never_moved_into_itself(
    root: Path, store: FolderStore, target: str
) -> None:
    """A folder moved under itself cannot be done (`rename(2)` refuses it). The move is
    refused, and the folder is left exactly as it was: no folder made on the way to the target
    stays behind."""
    _put(root, "guides/job/interviews.md", b"# Interviews\n")
    _put(root, "guides/job/cv/tips.md", b"# Tips\n")
    before = _files(root)

    with pytest.raises((FolderUnavailableError, ValueError)):
        await store.move(PurePosixPath("guides/job"), PurePosixPath(target))

    assert _files(root) == before
    assert _names(root / "guides" / "job") == ["cv", "interviews.md"]


def _case_sensitive(folder: Path) -> bool:
    probe = folder / "case-probe"
    probe.touch()
    try:
        return not (folder / "CASE-PROBE").exists()
    finally:
        probe.unlink()


async def test_a_rename_that_changes_only_capitals(root: Path, store: FolderStore) -> None:
    """On a file system that tells capitals apart (Linux), `a.md` → `A.md` and `job/` → `Job/`
    are renames like any other: the target is not there, so nothing is refused."""
    if not _case_sensitive(root):
        pytest.skip("this file system does not tell capitals apart")
    _put(root, "notes/a.md", b"# A\n")
    _put(root, "guides/job/interviews.md", b"# Interviews\n")

    await store.move(PurePosixPath("notes/a.md"), PurePosixPath("notes/A.md"))
    await store.move(PurePosixPath("guides/job"), PurePosixPath("guides/Job"))

    assert _files(root) == {"notes/A.md": "# A\n", "guides/Job/interviews.md": "# Interviews\n"}


@pytest.mark.parametrize("name", ["", "."])
async def test_the_learning_folder_itself_is_never_trashed(
    root: Path, store: FolderStore, name: str
) -> None:
    """The folder itself is no entry of the library: deleting it is refused before the disk is
    touched, and nothing moves."""
    _put(root, "notes/a.md", b"# A\n")

    with pytest.raises(PathOutsideFolderError):
        await store.trash(PurePosixPath(name))

    assert _files(root) == {"notes/a.md": "# A\n"}
    assert _names(root) == ["notes"]


async def test_the_trash_is_never_trashed_into_itself(root: Path, store: FolderStore) -> None:
    """`.trash` is out of the library's reach (its paths refuse dot-names), but the store must
    not lose it either if asked: moving the trash into itself is refused, and everything in it
    stays where it was."""
    _put(root, ".trash/notes/a.md", b"first\n")
    _put(root, "notes/a.md", b"# A\n")
    before = _files(root)

    with pytest.raises((FolderUnavailableError, ValueError, ports.EntryExistsError)):
        await store.trash(PurePosixPath(".trash"))

    assert _files(root) == before
    assert _names(root / ".trash") == ["notes"]


async def test_trashing_a_link_moves_the_link_not_what_it_leads_to(
    root: Path, store: FolderStore
) -> None:
    """A link inside the folder to a folder (or a note) inside: deleting the link moves the link
    to `.trash/`, and the notes it led to stay where they are."""
    _put(root, "notes/a.md", b"# A\n")
    (root / "shortcut").symlink_to(root / "notes", target_is_directory=True)
    (root / "latest.md").symlink_to(root / "notes" / "a.md")

    folder_link = await store.trash(PurePosixPath("shortcut"))
    note_link = await store.trash(PurePosixPath("latest.md"))

    assert folder_link == PurePosixPath(".trash/shortcut")
    assert note_link == PurePosixPath(".trash/latest.md")
    assert (root / ".trash" / "shortcut").is_symlink()
    assert (root / ".trash" / "latest.md").is_symlink()
    assert (root / "notes" / "a.md").read_bytes() == b"# A\n"
    assert _names(root) == [".trash", "notes"]


LATIN_1 = os.fsdecode(b"caf\xe9")
""""café" as an older system wrote it, in Latin-1: not UTF-8, so Python keeps the byte as a
surrogate escape (`'caf\\udce9'`), which no JSON answer can carry."""


async def test_scan_leaves_out_names_that_are_not_utf8(root: Path, store: FolderStore) -> None:
    """Ruling (Task 2 audit): a file or folder whose name is not UTF-8 (copied from an old disk
    or a zip made elsewhere) cannot be sent to the UI, so it would turn the tree into a 500.
    `scan` leaves it out, and with a folder, everything inside it; the rest is listed as ever."""
    _put(root, "notes/a.md", b"# A\n")
    try:
        _put(root, f"notes/{LATIN_1}.md", b"# Caf\xe9\n")
    except OSError:
        pytest.skip("this file system refuses names that are not UTF-8")
    _put(root, f"notes/{LATIN_1}.json", b"{}\n")
    _put(root, f"{LATIN_1}/inside.md", b"# Inside\n")
    _put(root, f"{LATIN_1}/deeper/x.md", b"# X\n")
    _put(root, f"notes/{LATIN_1}/y.md", b"# Y\n")

    everything = await store.scan()
    notes = await store.scan(PurePosixPath("notes"), recursive=False)

    assert everything == [_entry(root, "notes", "folder"), _entry(root, "notes/a.md", "file")]
    assert notes == [_entry(root, "notes/a.md", "file")]
