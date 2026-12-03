"""One read cache for the learning folder, shared by every reader: the library's tree, panel and
search, the tutor's memory, the Settings status and the note-taker's listings.

Texts and parsed session notes are kept by folder, path and stamp: a file is read again only
when its stamp changed, and a file gone from a scan is forgotten. Listing is one walk with
`stat` calls, so a warm look at a thousand notes touches no file's content. The stamp kept is the
one of the bytes read, so a version built from it always matches its text.
"""

from dataclasses import dataclass
from pathlib import Path, PurePosixPath

from vt_api.domain.notebook.paths import SESSIONS_DIR
from vt_api.domain.notebook.session import SessionMeta, read_session_meta
from vt_api.ports.notebook import FOLDER_ROOT, Entry, FolderStore, Stamp

type _Key = tuple[Path, PurePosixPath]


@dataclass(frozen=True, slots=True)
class CachedText:
    path: PurePosixPath
    text: str
    stamp: Stamp


@dataclass(frozen=True, slots=True)
class SearchView:
    """A note as search reads it: its title and its text folded (case and accents aside),
    for the version `stamp` of the note."""

    stamp: Stamp
    title: str
    folded: str


def _in_scope(path: PurePosixPath, directory: PurePosixPath, *, recursive: bool) -> bool:
    if recursive:
        return directory == FOLDER_ROOT or directory in path.parents
    return path.parent == directory


class FolderCache:
    def __init__(self) -> None:
        self._texts: dict[_Key, CachedText] = {}
        self._metas: dict[_Key, tuple[Stamp, SessionMeta | None]] = {}
        self._search: dict[_Key, SearchView] = {}

    async def entries(self, store: FolderStore) -> list[Entry]:
        """Every folder and file in the folder, from one scan (never kept: always current)."""
        return await store.scan(FOLDER_ROOT, recursive=True)

    async def texts(
        self, store: FolderStore, directory: PurePosixPath, *, recursive: bool
    ) -> list[CachedText]:
        """The text of every file under `directory`, reading only those whose stamp changed."""
        root = store.root
        files = [
            entry
            for entry in await store.scan(directory, recursive=recursive)
            if entry.kind == "file"
        ]
        present = {entry.path for entry in files}
        for key in [
            key
            for key in self._texts
            if key[0] == root
            and key[1] not in present
            and _in_scope(key[1], directory, recursive=recursive)
        ]:
            del self._texts[key]
            self._search.pop(key, None)
        found: list[CachedText] = []
        for entry in files:
            key = (root, entry.path)
            cached = self._texts.get(key)
            if cached is None or cached.stamp != entry.stamp:
                read = await store.read(entry.path)
                if read is None:  # gone since the scan
                    self._texts.pop(key, None)
                    continue
                cached = CachedText(path=entry.path, text=read.text, stamp=read.stamp)
                self._texts[key] = cached
            found.append(cached)
        return found

    def search_view(self, root: Path, path: PurePosixPath, stamp: Stamp) -> SearchView | None:
        """The note's search view, when it was made for this version of the note."""
        view = self._search.get((root, path))
        return view if view is not None and view.stamp == stamp else None

    def keep_search_view(self, root: Path, path: PurePosixPath, view: SearchView) -> None:
        """Keeps `view` for searches of the note at `path` in the folder `root`, until it
        changes or leaves the folder."""
        self._search[(root, path)] = view

    async def session_metas(self, store: FolderStore) -> list[SessionMeta]:
        """Every readable session note directly in `sessions/`, parsed once per stamp."""
        root = store.root
        metas: list[SessionMeta] = []
        texts = await self.texts(store, SESSIONS_DIR, recursive=False)
        present = {(root, cached.path) for cached in texts}
        for key in [key for key in self._metas if key[0] == root and key not in present]:
            if key[1].parent == SESSIONS_DIR:
                del self._metas[key]
        for cached in texts:
            key = (root, cached.path)
            parsed = self._metas.get(key)
            if parsed is None or parsed[0] != cached.stamp:
                parsed = (cached.stamp, read_session_meta(cached.path, cached.text))
                self._metas[key] = parsed
            if parsed[1] is not None:
                metas.append(parsed[1])
        return metas
