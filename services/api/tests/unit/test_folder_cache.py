"""The read cache (spec: "API" → "The read cache"; plan: Review Focus 5).

One cache, shared by every reader (the tree, the panel, search, the tutor's memory, the Settings
status, the note-taker), keeps file texts and parsed session notes by folder, path and stamp. A
file is read again only when its stamp (mtime and size) changed, and a file gone from a scan is
dropped. Switching folders in Settings never shows the old folder's text, even for files with
the same relative path and the same stamp. The cached stamp is the one of the bytes read, so a
version built from it always matches its text.

A counting store over the real adapter, on a temp dir.
"""

import asyncio
import builtins
import os
import shutil
from collections import Counter
from collections.abc import Callable
from datetime import datetime, timedelta, timezone
from pathlib import Path, PurePosixPath

import pytest

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.notebook.frontmatter import join_front_matter
from vt_api.domain.notebook.session import SessionMeta, read_session_meta
from vt_api.ports.notebook import Entry, FileText, Stamp
from vt_api.services.folder_cache import CachedText, FolderCache

NOTES = PurePosixPath("notes")
TOP = PurePosixPath()
"""The learning folder itself, as the directory to scan."""
STARTED = datetime(2026, 12, 1, 15, 30, tzinfo=timezone(timedelta(hours=-3)))
MTIME_NS = 1_796_083_200_000_000_000
"""2026-12-01 00:00 UTC: a modification time given to files by hand."""


class CountingStore:
    """The local folder, counting what the cache asks of it: reads per path, and every scan.
    `before_read`, when set, runs right before a read reaches the disk (another app saving the
    file in that very instant)."""

    def __init__(self, root: Path) -> None:
        self._inner = LocalFolderStore(root)
        self.reads: Counter[PurePosixPath] = Counter()
        self.scans: builtins.list[tuple[PurePosixPath, bool]] = []
        self.before_read: Callable[[PurePosixPath], None] | None = None

    @property
    def root(self) -> Path:
        return self._inner.root

    async def ensure(self) -> None:
        await self._inner.ensure()

    async def read(self, path: PurePosixPath) -> FileText | None:
        self.reads[path] += 1
        if self.before_read is not None:
            self.before_read(path)
        return await self._inner.read(path)

    async def write(self, path: PurePosixPath, text: str) -> None:
        await self._inner.write(path, text)

    async def write_if_unchanged(
        self, path: PurePosixPath, text: str, expected: Stamp | None
    ) -> bool:
        return await self._inner.write_if_unchanged(path, text, expected)

    async def list(
        self, directory: PurePosixPath, *, recursive: bool = False
    ) -> builtins.list[PurePosixPath]:
        return await self._inner.list(directory, recursive=recursive)

    async def scan(
        self, directory: PurePosixPath = TOP, *, recursive: bool = True
    ) -> builtins.list[Entry]:
        self.scans.append((directory, recursive))
        return await self._inner.scan(directory, recursive=recursive)

    async def make_folder(self, path: PurePosixPath) -> None:
        await self._inner.make_folder(path)

    async def move(self, source: PurePosixPath, target: PurePosixPath) -> None:
        await self._inner.move(source, target)

    async def trash(self, path: PurePosixPath) -> PurePosixPath:
        return await self._inner.trash(path)


def _put(root: Path, relative: str, text: str) -> Path:
    """A file the learner (or another app) wrote."""
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def _stamp(path: Path) -> Stamp:
    status = path.stat()
    return Stamp(mtime_ns=status.st_mtime_ns, size=status.st_size)


def _touch(path: Path, mtime_ns: int) -> None:
    os.utime(path, ns=(mtime_ns, mtime_ns))


def _cached(root: Path, relative: str, text: str) -> CachedText:
    """What the cache should give for `relative`: its text, and its stamp on disk now."""
    return CachedText(path=PurePosixPath(relative), text=text, stamp=_stamp(root / relative))


def _sorted(texts: list[CachedText]) -> list[CachedText]:
    return sorted(texts, key=lambda cached: cached.path)


def _session(started: datetime, *, notes: str = "pending", summary: str | None = None) -> str:
    meta: dict[str, object] = {
        "type": "session",
        "started": started.isoformat(),
        "ended": (started + timedelta(minutes=20)).isoformat(),
        "level": "B1",
        "notes": notes,
        "summary": summary,
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** Yesterday I goed there.\n\n")


def _meta(root: Path, relative: str) -> SessionMeta:
    path = PurePosixPath(relative)
    meta = read_session_meta(path, (root / relative).read_text(encoding="utf-8"))
    assert meta is not None
    return meta


def _sorted_metas(metas: list[SessionMeta]) -> list[SessionMeta]:
    return sorted(metas, key=lambda meta: meta.path)


@pytest.fixture
def root(tmp_path: Path) -> Path:
    folder = tmp_path / "learning"
    folder.mkdir()
    return folder


# ---------------------------------------------------------------- texts


async def test_folder_cache_reads_only_changed_files(root: Path) -> None:
    """Three notes are read once, however often they are asked for. After one changes, only it
    is read again; a file removed is gone from the result. Files outside the folder asked for
    are never read."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "notes/b.md", "# B\n")
    _put(root, "notes/deeper/c.md", "# C\n")
    _put(root, "guides/d.md", "# D\n")
    store = CountingStore(root)
    cache = FolderCache()
    a, b, c = (
        _cached(root, "notes/a.md", "# A\n"),
        _cached(root, "notes/b.md", "# B\n"),
        _cached(root, "notes/deeper/c.md", "# C\n"),
    )

    first = await cache.texts(store, NOTES, recursive=True)
    again = await cache.texts(store, NOTES, recursive=True)

    assert _sorted(first) == _sorted(again) == [a, b, c]
    assert store.reads == Counter({a.path: 1, b.path: 1, c.path: 1})

    _put(root, "notes/b.md", "# B, longer now\n")
    changed = await cache.texts(store, NOTES, recursive=True)

    new_b = _cached(root, "notes/b.md", "# B, longer now\n")
    assert _sorted(changed) == [a, new_b, c]
    assert store.reads == Counter({a.path: 1, b.path: 2, c.path: 1})

    (root / "notes" / "deeper" / "c.md").unlink()
    removed = await cache.texts(store, NOTES, recursive=True)

    assert _sorted(removed) == [a, new_b]
    assert store.reads == Counter({a.path: 1, b.path: 2, c.path: 1})


async def test_folder_cache_scopes_share_their_reads(root: Path) -> None:
    """Every reader asks for its own part of the folder (search for all of it, the panel for
    `sessions/`): a file read for one is not read again for another while its stamp holds. One
    level of a folder does not count the files deeper down as gone, since they are still there."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "notes/deeper/c.md", "# C\n")
    _put(root, "guides/d.md", "# D\n")
    store = CountingStore(root)
    cache = FolderCache()
    a, c, d = (
        _cached(root, "notes/a.md", "# A\n"),
        _cached(root, "notes/deeper/c.md", "# C\n"),
        _cached(root, "guides/d.md", "# D\n"),
    )

    everything = await cache.texts(store, PurePosixPath(), recursive=True)
    notes = await cache.texts(store, NOTES, recursive=True)
    one_level = await cache.texts(store, NOTES, recursive=False)
    notes_again = await cache.texts(store, NOTES, recursive=True)

    assert _sorted(everything) == [d, a, c]
    assert _sorted(notes) == _sorted(notes_again) == [a, c]
    assert _sorted(one_level) == [a]
    assert store.reads == Counter({a.path: 1, c.path: 1, d.path: 1})


async def test_folder_cache_forgets_a_file_gone_from_a_scan(root: Path) -> None:
    """A file gone from a scan is dropped, not merely hidden: when a file with the very same
    stamp appears there later (a sync tool restoring it with its old modification time, but with
    another text), that text is read."""
    file = _put(root, "notes/a.md", "# Mine\n")
    stamp = _stamp(file)
    path = PurePosixPath("notes/a.md")
    store = CountingStore(root)
    cache = FolderCache()

    assert await cache.texts(store, NOTES, recursive=True) == [
        CachedText(path=path, text="# Mine\n", stamp=stamp)
    ]

    file.unlink()

    assert await cache.texts(store, NOTES, recursive=True) == []

    _put(root, "notes/a.md", "# Them\n")  # the same size
    _touch(file, stamp.mtime_ns)
    assert _stamp(file) == stamp

    assert await cache.texts(store, NOTES, recursive=True) == [
        CachedText(path=path, text="# Them\n", stamp=stamp)
    ]
    assert store.reads[path] == 2


async def test_folder_cache_keeps_the_stamp_of_the_text_it_read(root: Path) -> None:
    """Anti-goal: "A stale editor overwrites a newer file". Obsidian saves the note between the
    cache's scan and its read: the cached stamp is the stamp of the bytes read (the new ones),
    never the scan's, so the version the library hands out always belongs to its text."""
    file = _put(root, "notes/a.md", "# Draft\n")
    path = PurePosixPath("notes/a.md")
    store = CountingStore(root)

    def obsidian_saves(read: PurePosixPath) -> None:
        if read == path and store.reads[path] == 1:
            file.write_text("# Draft, saved in Obsidian\n", encoding="utf-8")

    store.before_read = obsidian_saves

    texts = await FolderCache().texts(store, NOTES, recursive=True)

    assert texts == [_cached(root, "notes/a.md", "# Draft, saved in Obsidian\n")]


@pytest.mark.parametrize(
    "shift_ns",
    [1_000_000_000, -3_600_000_000_000],
    ids=["a later mtime", "an earlier mtime (restored from a backup)"],
)
async def test_folder_cache_same_size_new_mtime_is_read_again(root: Path, shift_ns: int) -> None:
    """Review Focus 5: another app replaces the file with a new one of the same size ("teh" →
    "the") and another modification time, later or earlier. The new text is read, with its
    stamp."""
    file = _put(root, "notes/interview.md", "- teh interview\n")
    path = PurePosixPath("notes/interview.md")
    before = _stamp(file)
    store = CountingStore(root)
    cache = FolderCache()

    assert await cache.texts(store, NOTES, recursive=True) == [
        CachedText(path=path, text="- teh interview\n", stamp=before)
    ]

    replacement = root.parent / "interview.md.new"
    replacement.write_text("- the interview\n", encoding="utf-8")
    _touch(replacement, before.mtime_ns + shift_ns)
    replacement.replace(file)
    after = _stamp(file)
    assert after.size == before.size
    assert after.mtime_ns != before.mtime_ns

    assert await cache.texts(store, NOTES, recursive=True) == [
        CachedText(path=path, text="- the interview\n", stamp=after)
    ]
    assert store.reads[path] == 2


# ---------------------------------------------------------------- entries


async def test_folder_cache_entries_are_one_scan_of_the_whole_folder(root: Path) -> None:
    """The tree and the panel's "recent" need only stamps: one scan of the whole folder each
    time, no file read, and never stale."""
    _put(root, "progress.md", "# Goals\n")
    _put(root, "sessions/2026-12-01-1530.md", _session(STARTED))
    _put(root, "guides/job/interviews.md", "# Interviews\n")
    store = CountingStore(root)
    cache = FolderCache()

    entries = await cache.entries(store)

    assert entries == await LocalFolderStore(root).scan()
    assert store.scans == [(PurePosixPath(), True)]
    assert store.reads == Counter()

    _put(root, "notes/new.md", "# New\n")
    later = await cache.entries(store)

    assert later == await LocalFolderStore(root).scan()
    assert PurePosixPath("notes/new.md") in [entry.path for entry in later]
    assert len(store.scans) == 2
    assert store.reads == Counter()


# ---------------------------------------------------------------- session notes


async def test_folder_cache_parses_session_notes_once_per_stamp(root: Path) -> None:
    """The tutor's memory, the Settings status and the note-taker read every session note's
    front matter: each file in `sessions/` is read once per stamp, the learner's own files there
    too (they are no session note, and stay none until they change). As before the cache, only
    the files directly in `sessions/` count, and nothing outside it is read."""
    pending = "sessions/2026-12-01-1530.md"
    done = "sessions/2026-11-30-1000.md"
    own = "sessions/my-own-list.md"
    _put(root, pending, _session(STARTED))
    _put(root, done, _session(STARTED - timedelta(days=1), notes="done", summary="Done."))
    _put(root, own, "Words I like: thrilled, eager.\n")
    _put(root, "sessions/old/2025-01-01-0800.md", _session(STARTED - timedelta(days=365)))
    _put(root, "guides/job/interviews.md", "# Interviews\n")
    store = CountingStore(root)
    cache = FolderCache()

    first = await cache.session_metas(store)
    again = await cache.session_metas(store)

    assert _sorted_metas(first) == _sorted_metas(again) == [_meta(root, done), _meta(root, pending)]
    assert store.reads == Counter({PurePosixPath(p): 1 for p in (pending, done, own)})

    # The note-taker completes the pending note: only it is read again.
    _put(root, pending, _session(STARTED, notes="done", summary="Practised an interview."))
    completed = await cache.session_metas(store)

    assert _sorted_metas(completed) == [_meta(root, done), _meta(root, pending)]
    assert _meta(root, pending).notes == "done"
    assert store.reads == Counter(
        {PurePosixPath(pending): 2, PurePosixPath(done): 1, PurePosixPath(own): 1}
    )

    # The learner deletes the older note: it is gone, and nothing is read.
    (root / done).unlink()
    remaining = await cache.session_metas(store)

    assert remaining == [_meta(root, pending)]
    assert store.reads == Counter(
        {PurePosixPath(pending): 2, PurePosixPath(done): 1, PurePosixPath(own): 1}
    )


# ---------------------------------------------------------------- one cache, many folders


async def test_folder_cache_never_mixes_folders(tmp_path: Path) -> None:
    """Review Focus 5: the folder is switched in Settings while the cache is warm. Both folders
    hold the same relative paths, with the same sizes and modification times, so only the folder
    tells them apart: each store gets its own texts, session notes and entries, before and after
    switching back."""
    one, two = tmp_path / "one", tmp_path / "two"
    for root, word in ((one, "uno"), (two, "dos")):
        _put(root, "notes/a.md", f"# Folder {word}\n")
        _put(root, "sessions/2026-12-01-1530.md", _session(STARTED, summary=f"Summary {word}."))
        _touch(root / "notes" / "a.md", MTIME_NS)
        _touch(root / "sessions" / "2026-12-01-1530.md", MTIME_NS)
    _put(two, "notes/only-in-two.md", "# Only in two\n")
    for relative in ("notes/a.md", "sessions/2026-12-01-1530.md"):
        assert _stamp(one / relative) == _stamp(two / relative)
    first, second = CountingStore(one), CountingStore(two)
    cache = FolderCache()

    one_texts = await cache.texts(first, NOTES, recursive=True)
    one_metas = await cache.session_metas(first)
    two_texts = await cache.texts(second, NOTES, recursive=True)
    two_metas = await cache.session_metas(second)
    two_entries = await cache.entries(second)
    one_again = await cache.texts(first, NOTES, recursive=True)
    one_metas_again = await cache.session_metas(first)
    one_entries = await cache.entries(first)

    assert (
        _sorted(one_texts) == _sorted(one_again) == [_cached(one, "notes/a.md", "# Folder uno\n")]
    )
    assert _sorted(two_texts) == [
        _cached(two, "notes/a.md", "# Folder dos\n"),
        _cached(two, "notes/only-in-two.md", "# Only in two\n"),
    ]
    assert [meta.summary for meta in one_metas] == ["Summary uno."]
    assert [meta.summary for meta in one_metas_again] == ["Summary uno."]
    assert [meta.summary for meta in two_metas] == ["Summary dos."]
    assert one_entries == await LocalFolderStore(one).scan()
    assert two_entries == await LocalFolderStore(two).scan()
    assert second.reads[PurePosixPath("notes/a.md")] == 1
    assert second.reads[PurePosixPath("sessions/2026-12-01-1530.md")] == 1


async def test_folder_cache_is_shared_by_stores_on_the_same_folder(root: Path) -> None:
    """The api makes a new store each time it looks at the folder in use (`folders=
    LocalFolderStore`): the cache is keyed by the folder, not by the store object, or it would
    never be warm."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "sessions/2026-12-01-1530.md", _session(STARTED))
    cache = FolderCache()
    first, later = CountingStore(root), CountingStore(root)

    await cache.texts(first, NOTES, recursive=True)
    await cache.session_metas(first)
    texts = await cache.texts(later, NOTES, recursive=True)
    metas = await cache.session_metas(later)

    assert texts == [_cached(root, "notes/a.md", "# A\n")]
    assert metas == [_meta(root, "sessions/2026-12-01-1530.md")]
    assert later.reads == Counter()


# ---------------------------------------------------------------- audit (library Task 2)


async def test_folder_cache_concurrent_readers_agree(root: Path) -> None:
    """The panel, search and the Settings status ask at the same moment, on a cold cache: each
    gets every note with its own text and stamp, nothing fails, and afterwards the cache is warm
    for all of them (one more look reads nothing)."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "notes/deeper/c.md", "# C\n")
    _put(root, "sessions/2026-12-01-1530.md", _session(STARTED))
    store = CountingStore(root)
    cache = FolderCache()
    notes = [_cached(root, "notes/a.md", "# A\n"), _cached(root, "notes/deeper/c.md", "# C\n")]
    session = _cached(root, "sessions/2026-12-01-1530.md", _session(STARTED))

    results = await asyncio.gather(
        cache.texts(store, NOTES, recursive=True),
        cache.texts(store, TOP, recursive=True),
        cache.texts(store, NOTES, recursive=False),
        cache.session_metas(store),
        cache.texts(store, NOTES, recursive=True),
    )

    assert _sorted(results[0]) == _sorted(results[4]) == notes
    assert _sorted(results[1]) == [notes[0], notes[1], session]
    assert _sorted(results[2]) == [notes[0]]
    assert results[3] == [_meta(root, "sessions/2026-12-01-1530.md")]
    reads = store.reads.copy()

    assert _sorted(await cache.texts(store, TOP, recursive=True)) == [notes[0], notes[1], session]
    assert await cache.session_metas(store) == [_meta(root, "sessions/2026-12-01-1530.md")]
    assert store.reads == reads


async def test_folder_cache_leaves_out_a_file_gone_before_its_read(root: Path) -> None:
    """The learner deletes a note (or a whole folder) in Obsidian between the cache's scan and
    its read: that note is left out, nothing fails, and it is not read again later."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "notes/b.md", "# B\n")
    _put(root, "notes/deeper/c.md", "# C\n")
    store = CountingStore(root)

    def obsidian_deletes(read: PurePosixPath) -> None:
        if read == PurePosixPath("notes/b.md"):
            (root / "notes" / "b.md").unlink()
        if read == PurePosixPath("notes/deeper/c.md"):
            shutil.rmtree(root / "notes" / "deeper")

    store.before_read = obsidian_deletes
    cache = FolderCache()

    texts = await cache.texts(store, NOTES, recursive=True)
    store.before_read = None
    again = await cache.texts(store, NOTES, recursive=True)

    assert texts == again == [_cached(root, "notes/a.md", "# A\n")]
    assert store.reads == Counter(
        {
            PurePosixPath("notes/a.md"): 1,
            PurePosixPath("notes/b.md"): 1,
            PurePosixPath("notes/deeper/c.md"): 1,
        }
    )


async def test_folder_cache_gives_what_the_scan_lists(root: Path) -> None:
    """The cache reads what `scan` lists, `.json` files included (callers keep what they show),
    and nothing else: never the note-taker's `.tutor/state.json`, another app's dot-folder, a
    file that is no note, or a folder whose name ends in `.md`."""
    _put(root, "notes/a.md", "# A\n")
    _put(root, "notes/cards.json", '{"cards": []}\n')
    _put(root, "notes/picture.png", "not a note\n")
    _put(root, "notes/.draft.md", "# Hidden\n")
    _put(root, "notes/archive.md/old.md", "# Old\n")
    _put(root, ".tutor/state.json", "{}\n")
    _put(root, ".obsidian/app.json", "{}\n")
    store = CountingStore(root)

    texts = await FolderCache().texts(store, TOP, recursive=True)

    assert _sorted(texts) == [
        _cached(root, "notes/a.md", "# A\n"),
        _cached(root, "notes/archive.md/old.md", "# Old\n"),
        _cached(root, "notes/cards.json", '{"cards": []}\n'),
    ]
    assert set(store.reads) == {
        PurePosixPath("notes/a.md"),
        PurePosixPath("notes/archive.md/old.md"),
        PurePosixPath("notes/cards.json"),
    }


async def test_folder_cache_follows_a_session_note_that_moves(root: Path) -> None:
    """A session note renamed within `sessions/` is known by its new name; moved out of
    `sessions/` it is no session note any more (its text is the moved file's, under its new
    path); moved back, it counts again. A rename keeps the stamp, so only the path tells the
    places apart."""
    pending = "sessions/2026-12-01-1530.md"
    renamed = PurePosixPath("sessions/interview.md")
    moved = PurePosixPath("notes/interview.md")
    _put(root, pending, _session(STARTED))
    store = CountingStore(root)
    cache = FolderCache()
    assert await cache.session_metas(store) == [_meta(root, pending)]

    await store.move(PurePosixPath(pending), renamed)
    after_rename = await cache.session_metas(store)

    assert [meta.path for meta in after_rename] == [renamed]
    assert after_rename == [_meta(root, str(renamed))]

    await store.move(renamed, moved)

    assert await cache.session_metas(store) == []
    assert await cache.texts(store, NOTES, recursive=True) == [
        _cached(root, str(moved), _session(STARTED))
    ]

    await store.move(moved, PurePosixPath(pending))

    assert await cache.session_metas(store) == [_meta(root, pending)]
    assert await cache.texts(store, NOTES, recursive=True) == []
