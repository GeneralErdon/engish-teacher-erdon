"""The folder browser (spec: "The folder browser (Settings → Learning)", "Security and privacy").

The learner picks the learning folder from folders on the computer that runs the api, so the
choice is right wherever the api runs (Docker, another machine, a phone's browser). The browser
lists folder names only, never files; dot-folders are hidden; names are sorted ignoring case, and
at most 500 are given. A path that is not a folder that can be read is refused with its reason,
so the dialog can show it and stay usable. Real folders in a temp directory.
"""

import os
import threading
from collections.abc import Iterator
from pathlib import Path

import pytest

from vt_api.adapters.folder_browser import LocalFolderBrowser
from vt_api.ports.notebook import FolderBrowser, FolderNotListableError

LISTED_MAX = 500

_NOT_AS_ROOT = pytest.mark.skipif(os.geteuid() == 0, reason="root ignores permissions")


@pytest.fixture
def browser() -> FolderBrowser:
    return LocalFolderBrowser()


async def test_folder_browser_lists_subfolders_only(tmp_path: Path, browser: FolderBrowser) -> None:
    """The subfolders' names, as they are written (spaces, accents, capitals), sorted by
    `casefold` (`apps` before `Documents`). Files and dot-folders (`.config`, `.cache`) are left
    out. `parent` is the folder above, for the Up button."""
    home = tmp_path / "home"
    for name in ("Documents", "music", "Zeta", "apps", "Inglés con Ñoño", ".config", ".cache"):
        (home / name).mkdir(parents=True)
    (home / "notes.md").write_text("a file, not a folder\n", encoding="utf-8")
    (home / ".profile").write_text("a hidden file\n", encoding="utf-8")

    path, parent, names = await browser.listing(home)

    assert path == home
    assert parent == tmp_path
    assert names == ["apps", "Documents", "Inglés con Ñoño", "music", "Zeta"]


async def test_folder_browser_lists_at_most_500(tmp_path: Path, browser: FolderBrowser) -> None:
    """A folder with 520 subfolders (a downloads folder, a mail archive): the first 500 in the
    order shown, never an unbounded list."""
    crowded = tmp_path / "crowded"
    made = [f"{'F' if number % 2 else 'f'}older {number:03d}" for number in range(520)]
    for name in made:
        (crowded / name).mkdir(parents=True)

    _, _, names = await browser.listing(crowded)

    assert len(names) == LISTED_MAX
    assert names == sorted(made, key=str.casefold)[:LISTED_MAX]
    assert names[:3] == ["folder 000", "Folder 001", "folder 002"]


async def test_the_file_system_root_has_no_parent(browser: FolderBrowser) -> None:
    """At `/` there is nowhere to go up to: `parent` is `None`, so the dialog disables Up."""
    path, parent, names = await browser.listing(Path("/"))

    assert path == Path("/")
    assert parent is None
    assert "usr" in names
    assert not [name for name in names if name.startswith(".")]
    assert names == sorted(names, key=str.casefold)


@pytest.mark.parametrize(
    "case",
    [
        "a file",
        "a missing folder",
        pytest.param("a folder nobody may read", marks=_NOT_AS_ROOT),
    ],
)
async def test_a_path_that_is_not_a_readable_folder_is_refused(
    tmp_path: Path, browser: FolderBrowser, case: str
) -> None:
    """`FolderNotListableError`, a `ValueError` (the route answers 422) whose message is
    "<path> is not a folder that can be read (<reason>).", so the dialog can show why."""
    path = tmp_path / "chosen"
    if case == "a file":
        path.write_text("a file, not a folder\n", encoding="utf-8")
    elif case == "a folder nobody may read":
        (path / "inside").mkdir(parents=True)
        path.chmod(0o000)

    try:
        with pytest.raises(FolderNotListableError) as caught:
            await browser.listing(path)
    finally:
        if path.is_dir():
            path.chmod(0o755)

    message = str(caught.value)
    assert isinstance(caught.value, ValueError)
    assert message.startswith(f"{path} is not a folder that can be read (")
    assert message.endswith(").")
    assert message.removeprefix(f"{path} is not a folder that can be read (").removesuffix(").")


async def test_links_to_folders_are_folders(tmp_path: Path, browser: FolderBrowser) -> None:
    """A link to a folder (a synced drive linked into the home folder, `/tmp` on macOS) opens as
    a folder, so it is listed by its own name. A link to a file, and a link to something gone,
    are not folders."""
    home = tmp_path / "home"
    (home / "Documents").mkdir(parents=True)
    elsewhere = tmp_path / "Dropbox"
    elsewhere.mkdir()
    (home / "Dropbox").symlink_to(elsewhere, target_is_directory=True)
    (home / "notes.md").write_text("a file\n", encoding="utf-8")
    (home / "latest.md").symlink_to(home / "notes.md")
    (home / "Unplugged").symlink_to(tmp_path / "usb", target_is_directory=True)

    _, _, names = await browser.listing(home)

    assert names == ["Documents", "Dropbox"]


async def test_the_folder_browser_touches_the_disk_only_in_a_worker_thread(
    tmp_path: Path, browser: FolderBrowser, monkeypatch: pytest.MonkeyPatch
) -> None:
    """As for the learning folder: the path asked for may be a network share that hangs, so
    every look at the disk (does it exist, is it a folder, what does it hold) happens in a
    worker thread, never on the event loop every open conversation shares."""
    home = tmp_path / "home"
    (home / "Documents").mkdir(parents=True)
    loop_thread = threading.get_ident()
    threads: list[int] = []
    real_scandir, real_exists, real_is_dir = os.scandir, Path.exists, Path.is_dir

    def scandir(path: Path) -> Iterator[os.DirEntry[str]]:
        threads.append(threading.get_ident())
        return real_scandir(path)

    def exists(self: Path, *, follow_symlinks: bool = True) -> bool:
        threads.append(threading.get_ident())
        return real_exists(self, follow_symlinks=follow_symlinks)

    def is_dir(self: Path, *, follow_symlinks: bool = True) -> bool:
        threads.append(threading.get_ident())
        return real_is_dir(self, follow_symlinks=follow_symlinks)

    monkeypatch.setattr(os, "scandir", scandir)
    monkeypatch.setattr(Path, "exists", exists)
    monkeypatch.setattr(Path, "is_dir", is_dir)

    _, _, names = await browser.listing(home)
    with pytest.raises(FolderNotListableError):
        await browser.listing(tmp_path / "missing")

    assert names == ["Documents"]
    assert threads  # not vacuous: the disk was looked at
    assert loop_thread not in threads


async def test_folder_names_that_are_not_utf8_are_left_out(
    tmp_path: Path, browser: FolderBrowser
) -> None:
    """Ruling (Task 2 audit): a folder whose name is not UTF-8 ("Música" written in Latin-1 by
    an older system) cannot be sent to the UI, so it would turn the listing into a 500. It is
    left out; the same name written in UTF-8 is listed."""
    home = tmp_path / "home"
    (home / "Documents").mkdir(parents=True)
    try:
        (home / os.fsdecode(b"M\xfasica")).mkdir()
    except OSError:
        pytest.skip("this file system refuses names that are not UTF-8")
    (home / "Música").mkdir()

    _, _, names = await browser.listing(home)

    assert names == ["Documents", "Música"]
