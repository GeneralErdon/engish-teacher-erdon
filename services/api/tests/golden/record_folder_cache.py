"""Record `folder_cache.json`: the read cache (`vt_api.services.folder_cache.FolderCache`) as the
Python api keeps it, over scripted changes to real folders, for
`services/api/tests/folder_cache.rs`.

Run from the repository root with the repository's virtual environment, then commit both files:

    .venv/bin/python -I services/api/tests/golden/record_folder_cache.py

Each scenario starts from empty folders (`one`, and `two` where a step names it) and one cache,
then runs its steps in order. Every file is written with a modification time given here, so its
stamp is the same on every run. The steps:
- `put`: writes `text` to the path, then sets its modification time to `mtime_ns`.
- `remove`: deletes the file. `move`: renames `[source, target]` (the stamp goes with it).
- `texts`: `cache.texts(store, PurePosixPath(texts), recursive=recursive)`; `vanish` lists files
  deleted right before their read (another app deleting them between the scan and the read).
  `result`: `[path, text, mtime_ns, size]` per text, in the order given.
- `metas`: `cache.session_metas(store)`. `result`: `[path, notes, summary]` per note, in order.
- `keep_view`: `cache.keep_search_view(root, path, SearchView(Stamp(mtime_ns, size), title, ""))`.
- `view`: `cache.search_view(root, path, Stamp(mtime_ns, size))`. `result`: its title, or null.
`reads` (on `texts` and `metas`): every path the store read during the step, in order. A step
acts on the folder `one` unless it names `"folder": "two"`. A new store is made for each step
over the same folder, as the api makes one for each look.

The topics: which files a scan forgets (`_in_scope`: the folder itself as `""` and `"."`, one
level, nested folders, a sibling whose name starts like the folder, a folder that is missing),
files gone between the scan and the read (cold, warm, changed), session notes parsed once per
stamp, pruned only in `sessions/` and kept by stamp after their text was forgotten, notes moved
in and out of `sessions/`, search views kept, forgotten and outliving a vanished file, and two
folders holding the same paths and stamps.

Left out, and pinned by the Rust tests as a ruling: a session note whose front matter makes
Python raise (an impossible date), which stopped `session_metas`; Rust leaves the note out.
"""

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path, PurePosixPath
from typing import Any

from vt_api.adapters.local_folder import LocalFolderStore
from vt_api.domain.notebook.frontmatter import join_front_matter
from vt_api.ports.notebook import FileText, Stamp
from vt_api.services.folder_cache import FolderCache, SearchView

OUTPUT = Path(__file__).with_name("folder_cache.json")

BASE_NS = 1_796_083_200_000_000_000
"""2026-12-01 00:00 UTC."""

type Step = dict[str, Any]


def _at(seconds: int) -> int:
    return BASE_NS + seconds * 1_000_000_000


class Store(LocalFolderStore):
    """The local folder, remembering every path read; files in `vanish` are deleted right
    before their read."""

    def __init__(self, root: Path, vanish: list[str]) -> None:
        super().__init__(root)
        self.reads: list[str] = []
        self._vanish = vanish

    async def read(self, path: PurePosixPath) -> FileText | None:
        self.reads.append(str(path))
        if str(path) in self._vanish:
            (self.root / path).unlink(missing_ok=True)
        return await super().read(path)


def _session(day: int, notes: str, summary: str | None) -> str:
    meta: dict[str, object] = {
        "type": "session",
        "started": f"2026-11-{day:02d}T15:30:00-03:00",
        "ended": f"2026-11-{day:02d}T15:50:00-03:00",
        "level": "B1",
        "notes": notes,
        "summary": summary,
    }
    return join_front_matter(meta, "\n## Conversation\n\n**You:** Yesterday I goed there.\n\n")


# ---------------------------------------------------------------- scenarios

SCOPE_FILES = [
    ("top.md", "# T\n", "# t\n"),
    ("notes/a.md", "# A\n", "# a\n"),
    ("notes/deeper/c.md", "# C\n", "# c\n"),
    ("notes/deeper/deepest/e.md", "# E\n", "# e\n"),
    ("notes-old/a.md", "# O\n", "# o\n"),
    ("guides/d.md", "# D\n", "# d\n"),
    ("sessions/s.md", "# S\n", "# s\n"),
    ("sessions/old/s.md", "# Z\n", "# z\n"),
]
"""Each file with its first text and the text of the same size it is restored with."""


def _scope(directory: str, recursive: bool) -> list[Step]:
    """Every file read; every file deleted; one scan of `directory`; every file back with its
    old stamp and another text of the same size; one look at everything: the files the scan
    forgot are read again, the others are still known by their stamps."""
    steps: list[Step] = [
        {"put": path, "text": text, "mtime_ns": _at(number)}
        for number, (path, text, _) in enumerate(SCOPE_FILES)
    ]
    steps.append({"texts": ".", "recursive": True})
    steps += [{"remove": path} for path, _, _ in SCOPE_FILES]
    steps.append({"texts": directory, "recursive": recursive})
    steps += [
        {"put": path, "text": restored, "mtime_ns": _at(number)}
        for number, (path, _, restored) in enumerate(SCOPE_FILES)
    ]
    steps.append({"texts": ".", "recursive": True})
    return steps


SCOPES = [
    ("", True),
    ("", False),
    (".", True),
    (".", False),
    ("notes", True),
    ("notes", False),
    ("notes/deeper", True),
    ("notes/deeper", False),
    ("notes/deeper/deepest", False),
    ("notes-old", True),
    ("sessions", False),
    ("sessions", True),
    ("guides", True),
    ("missing", True),
    ("notes/missing", False),
]


def _scenarios() -> list[tuple[str, list[Step]]]:
    scenarios = [
        (
            f"scope {directory or '<empty>'} {'recursive' if recursive else 'one level'}",
            _scope(directory, recursive),
        )
        for directory, recursive in SCOPES
    ]
    scenarios.append(
        (
            "vanish cold",
            [
                {"put": "notes/a.md", "text": "# A\n", "mtime_ns": _at(1)},
                {"put": "notes/b.md", "text": "# B\n", "mtime_ns": _at(2)},
                {"put": "notes/deeper/c.md", "text": "# C\n", "mtime_ns": _at(3)},
                {
                    "texts": "notes",
                    "recursive": True,
                    "vanish": ["notes/b.md", "notes/deeper/c.md"],
                },
                {"texts": "notes", "recursive": True},
                {"put": "notes/b.md", "text": "# b\n", "mtime_ns": _at(2)},
                {"texts": "notes", "recursive": True},
            ],
        )
    )
    scenarios.append(
        (
            "vanish warm",
            [
                {"put": "notes/a.md", "text": "# A\n", "mtime_ns": _at(1)},
                {"put": "notes/b.md", "text": "# B\n", "mtime_ns": _at(2)},
                {"texts": "notes", "recursive": True},
                {"texts": "notes", "recursive": True, "vanish": ["notes/a.md", "notes/b.md"]},
                {"put": "notes/b.md", "text": "# B changed\n", "mtime_ns": _at(5)},
                {"texts": "notes", "recursive": True, "vanish": ["notes/b.md"]},
                {"texts": "notes", "recursive": True},
                {"put": "notes/b.md", "text": "# Q\n", "mtime_ns": _at(2)},
                {"texts": "notes", "recursive": True},
                {"texts": ".", "recursive": False},
            ],
        )
    )
    scenarios.append(
        (
            "stamps",
            [
                {"put": "notes/a.md", "text": "- teh\n", "mtime_ns": _at(1)},
                {"texts": "notes", "recursive": True},
                {"put": "notes/a.md", "text": "- the\n", "mtime_ns": _at(2)},
                {"texts": "notes", "recursive": True},
                {"put": "notes/a.md", "text": "- thE\n", "mtime_ns": _at(-3600)},
                {"texts": "notes", "recursive": True},
                {"put": "notes/a.md", "text": "- THE\n", "mtime_ns": _at(-3600)},
                {"texts": "notes", "recursive": True},
                {"put": "notes/a.md", "text": "- the end\n", "mtime_ns": _at(-3600)},
                {"texts": "notes", "recursive": True},
            ],
        )
    )
    scenarios.append(
        (
            "session notes",
            [
                {"put": "sessions/p.md", "text": _session(1, "pending", None), "mtime_ns": _at(1)},
                {"put": "sessions/d.md", "text": _session(2, "done", "Done."), "mtime_ns": _at(2)},
                {"put": "sessions/own.md", "text": "Words I like: thrilled.\n", "mtime_ns": _at(3)},
                {
                    "put": "sessions/bad.md",
                    "text": "---\ntype: [session\n---\n",
                    "mtime_ns": _at(4),
                },
                {
                    "put": "sessions/old/o.md",
                    "text": _session(3, "done", "Old."),
                    "mtime_ns": _at(5),
                },
                {"put": "notes/n.md", "text": _session(4, "done", "Note."), "mtime_ns": _at(6)},
                {"metas": None},
                {"metas": None},
                {
                    "put": "sessions/p.md",
                    "text": _session(1, "done", "Practised."),
                    "mtime_ns": _at(7),
                },
                {"metas": None},
                {"remove": "sessions/d.md"},
                {"metas": None},
                {"texts": ".", "recursive": True},
                {"metas": None},
            ],
        )
    )
    scenarios.append(
        (
            "session notes that move",
            [
                {"put": "sessions/p.md", "text": _session(1, "pending", None), "mtime_ns": _at(1)},
                {"metas": None},
                {"move": ["sessions/p.md", "sessions/q.md"]},
                {"metas": None},
                {"move": ["sessions/q.md", "sessions/old/q.md"]},
                {"metas": None},
                {"texts": "sessions", "recursive": True},
                {"move": ["sessions/old/q.md", "notes/q.md"]},
                {"metas": None},
                {"texts": "notes", "recursive": True},
                {"move": ["notes/q.md", "sessions/p.md"]},
                {"metas": None},
            ],
        )
    )
    scenarios.append(
        (
            "a session note kept by stamp after its text was forgotten",
            [
                {"put": "sessions/x.md", "text": _session(1, "done", "Alpha."), "mtime_ns": _at(1)},
                {"metas": None},
                {"remove": "sessions/x.md"},
                {"texts": ".", "recursive": True},
                {"put": "sessions/x.md", "text": _session(1, "done", "Gamma."), "mtime_ns": _at(1)},
                {"metas": None},
                {"remove": "sessions/x.md"},
                {"metas": None},
                {"put": "sessions/x.md", "text": _session(1, "done", "Delta."), "mtime_ns": _at(1)},
                {"metas": None},
            ],
        )
    )
    scenarios.append(
        (
            "search views",
            [
                {"put": "notes/a.md", "text": "# A\n", "mtime_ns": _at(1)},
                {"put": "notes/deeper/c.md", "text": "# C\n", "mtime_ns": _at(2)},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 4},
                {"texts": ".", "recursive": True},
                {"keep_view": "notes/a.md", "mtime_ns": _at(1), "size": 4, "title": "A"},
                {"keep_view": "notes/deeper/c.md", "mtime_ns": _at(2), "size": 4, "title": "C"},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 4},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 5},
                {"view": "notes/a.md", "mtime_ns": _at(2), "size": 4},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 4, "folder": "two"},
                {"keep_view": "notes/a.md", "mtime_ns": _at(1), "size": 4, "title": "A2"},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 4},
                {"put": "notes/a.md", "text": "# A longer\n", "mtime_ns": _at(3)},
                {"texts": "notes", "recursive": True},
                {"view": "notes/a.md", "mtime_ns": _at(3), "size": 11},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 4},
                {"remove": "notes/deeper/c.md"},
                {"texts": "notes", "recursive": False},
                {"view": "notes/deeper/c.md", "mtime_ns": _at(2), "size": 4},
                {"texts": "notes", "recursive": True},
                {"view": "notes/deeper/c.md", "mtime_ns": _at(2), "size": 4},
            ],
        )
    )
    scenarios.append(
        (
            "search views outliving their file",
            [
                {"put": "notes/g.md", "text": "# G\n", "mtime_ns": _at(1)},
                {"texts": "notes", "recursive": True},
                {"keep_view": "notes/g.md", "mtime_ns": _at(1), "size": 4, "title": "G"},
                {"put": "notes/g.md", "text": "# G changed\n", "mtime_ns": _at(2)},
                {"texts": "notes", "recursive": True, "vanish": ["notes/g.md"]},
                {"view": "notes/g.md", "mtime_ns": _at(1), "size": 4},
                {"texts": "notes", "recursive": True},
                {"view": "notes/g.md", "mtime_ns": _at(1), "size": 4},
                {"put": "notes/g.md", "text": "# H\n", "mtime_ns": _at(1)},
                {"texts": "notes", "recursive": True},
                {"view": "notes/g.md", "mtime_ns": _at(1), "size": 4},
                {"keep_view": "notes/never.md", "mtime_ns": _at(1), "size": 4, "title": "N"},
                {"texts": ".", "recursive": True},
                {"view": "notes/never.md", "mtime_ns": _at(1), "size": 4},
                {"put": "notes/never.md", "text": "# N\n", "mtime_ns": _at(1)},
                {"texts": ".", "recursive": True},
                {"remove": "notes/never.md"},
                {"texts": ".", "recursive": True},
                {"view": "notes/never.md", "mtime_ns": _at(1), "size": 4},
            ],
        )
    )
    scenarios.append(
        (
            "two folders",
            [
                {"put": "notes/a.md", "text": "# uno\n", "mtime_ns": _at(1)},
                {"put": "notes/a.md", "text": "# dos\n", "mtime_ns": _at(1), "folder": "two"},
                {"put": "sessions/s.md", "text": _session(1, "done", "Uno."), "mtime_ns": _at(2)},
                {
                    "put": "sessions/s.md",
                    "text": _session(1, "done", "Dos."),
                    "mtime_ns": _at(2),
                    "folder": "two",
                },
                {"put": "notes/only.md", "text": "# only\n", "mtime_ns": _at(3), "folder": "two"},
                {"texts": "notes", "recursive": True},
                {"metas": None},
                {"texts": "notes", "recursive": True, "folder": "two"},
                {"metas": None, "folder": "two"},
                {"keep_view": "notes/a.md", "mtime_ns": _at(1), "size": 6, "title": "uno"},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 6, "folder": "two"},
                {"remove": "notes/a.md", "folder": "two"},
                {"texts": "notes", "recursive": True, "folder": "two"},
                {"texts": "notes", "recursive": True},
                {"view": "notes/a.md", "mtime_ns": _at(1), "size": 6},
                {"metas": None},
                {"metas": None, "folder": "two"},
            ],
        )
    )
    return scenarios


# ---------------------------------------------------------------- running them


async def _run(base: Path, steps: list[Step]) -> list[Step]:
    cache = FolderCache()
    recorded: list[Step] = []
    for step in steps:
        root = base / step.get("folder", "one")
        root.mkdir(exist_ok=True)
        done = dict(step)
        if "put" in step:
            path = root / step["put"]
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(step["text"], encoding="utf-8")
            os.utime(path, ns=(step["mtime_ns"], step["mtime_ns"]))
        elif "remove" in step:
            (root / step["remove"]).unlink()
        elif "move" in step:
            source, target = step["move"]
            (root / target).parent.mkdir(parents=True, exist_ok=True)
            (root / source).rename(root / target)
        elif "texts" in step:
            store = Store(root, step.get("vanish", []))
            texts = await cache.texts(
                store, PurePosixPath(step["texts"]), recursive=step["recursive"]
            )
            done["result"] = [
                [str(cached.path), cached.text, cached.stamp.mtime_ns, cached.stamp.size]
                for cached in texts
            ]
            done["reads"] = store.reads
        elif "metas" in step:
            store = Store(root, [])
            metas = await cache.session_metas(store)
            done["result"] = [[str(meta.path), meta.notes, meta.summary] for meta in metas]
            done["reads"] = store.reads
        elif "keep_view" in step:
            stamp = Stamp(mtime_ns=step["mtime_ns"], size=step["size"])
            view = SearchView(stamp=stamp, title=step["title"], folded="")
            cache.keep_search_view(root, PurePosixPath(step["keep_view"]), view)
        elif "view" in step:
            stamp = Stamp(mtime_ns=step["mtime_ns"], size=step["size"])
            found = cache.search_view(root, PurePosixPath(step["view"]), stamp)
            done["result"] = found.title if found is not None else None
        else:
            raise AssertionError(step)
        recorded.append(done)
    return recorded


def _line(item: object) -> str:
    return json.dumps(item, separators=(",", ":"), ensure_ascii=False)


def main() -> None:
    assert sys.version_info[:3] == (3, 14, 10), sys.version
    scenarios = []
    for name, steps in _scenarios():
        with tempfile.TemporaryDirectory() as temporary:
            recorded = asyncio.run(_run(Path(temporary), steps))
        scenarios.append({"name": name, "steps": recorded})
    names = [scenario["name"] for scenario in scenarios]
    assert len(names) == len(set(names))
    golden = {
        "versions": {"python": ".".join(str(part) for part in sys.version_info[:3])},
        "scenarios": scenarios,
    }
    text = (
        "{\n"
        f'"versions": {_line(golden["versions"])},\n'
        '"scenarios": [\n' + ",\n".join(_line(scenario) for scenario in scenarios) + "\n]\n}\n"
    )
    assert json.loads(text) == golden
    size = len(text.encode("utf-8"))
    assert size < 1000 * 1024, f"folder_cache.json would be {size} bytes"
    OUTPUT.write_text(text, encoding="utf-8")
    print(f"{OUTPUT.name}: {size} bytes, {len(scenarios)} scenarios")


if __name__ == "__main__":
    main()
