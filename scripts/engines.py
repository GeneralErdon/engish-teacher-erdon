"""Fetch the engines that `engines.toml` pins: `just engines`, CI and the installer builds.

    uv run --no-project scripts/engines.py fetch --dest .engines [--platform P] [--only NAMES]

`--only` takes a comma-separated list of llama, whisper and python (default: llama,whisper).

Each one lands in its own folder (`dest/llama/`, `dest/whisper/`, `dest/python/`), so the two
copies of the `ggml` libraries never mix. Archives are verified by SHA-256 and kept in
`dest/.cache/`, so a second fetch downloads nothing. Standard library only.
"""

import argparse
import hashlib
import platform as host
import shutil
import sys
import tarfile
import tempfile
import tomllib
import urllib.error
import urllib.request
import zipfile
from collections.abc import Collection
from pathlib import Path, PurePosixPath
from typing import Any, Literal

type Platform = Literal["linux-x86_64", "windows-x86_64"]
type Engine = Literal["llama", "whisper", "python"]

PLATFORMS: tuple[Platform, ...] = ("linux-x86_64", "windows-x86_64")
ENGINES: tuple[Engine, ...] = ("llama", "whisper", "python")
REPO = Path(__file__).resolve().parents[1]
ARCHIVE_SUFFIXES = (".tar.gz", ".tgz", ".zip")
_CHUNK = 1 << 20


class ChecksumMismatch(Exception):  # noqa: N818 (the plan's name)
    """A file is not the one `engines.toml` pins."""

    def __init__(self, file: Path | str, expected: str, actual: str) -> None:
        super().__init__(f"{file}: expected SHA-256 {expected}, got {actual}")
        self.expected = expected
        self.actual = actual


class UnsafeArchive(Exception):  # noqa: N818 (reads like ChecksumMismatch)
    """An archive member would land outside the folder it is extracted into."""


def current_platform() -> Platform:
    """This computer's platform, or an exit: the all-in-one app is Linux and Windows x86_64 only."""
    system, machine = host.system(), host.machine().lower()
    if machine in ("x86_64", "amd64"):
        if system == "Linux":
            return "linux-x86_64"
        if system == "Windows":
            return "windows-x86_64"
    raise SystemExit(
        f"engines.toml pins no engines for {system} {machine}: Linux and Windows x86_64 only."
    )


def load_manifest(path: Path) -> dict[str, Any]:
    return tomllib.loads(path.read_text(encoding="utf-8"))


def _sha256(file: Path) -> str:
    digest = hashlib.sha256()
    with file.open("rb") as stream:
        while chunk := stream.read(_CHUNK):
            digest.update(chunk)
    return digest.hexdigest()


def verify(file: Path, sha256: str) -> None:
    actual = _sha256(file)
    if actual != sha256.lower():
        raise ChecksumMismatch(file, sha256, actual)


def _suffix(url: str) -> str:
    for suffix in ARCHIVE_SUFFIXES:
        if url.endswith(suffix):
            return suffix
    raise ValueError(f"{url}: not a .tar.gz or .zip archive")


def _marker(engine: Engine, platform: Platform) -> str:
    """The file that marks the folder to lay out, relative to that folder."""
    windows = platform == "windows-x86_64"
    match engine:
        case "llama":
            return "llama-server.exe" if windows else "llama-server"
        case "whisper":
            return "whisper-server.exe" if windows else "whisper-server"
        case "python":
            return "python.exe" if windows else "bin/python3"


def _download(url: str, sha256: str, cache: Path) -> Path:
    """The archive from the cache when it is there and verified, else downloaded and verified.
    Only a verified download is ever kept under its final name."""
    cache.mkdir(parents=True, exist_ok=True)
    archive = cache / f"{sha256.lower()}{_suffix(url)}"
    if archive.is_file():
        try:
            verify(archive, sha256)
        except ChecksumMismatch:
            archive.unlink()
        else:
            return archive
    partial = archive.with_name(archive.name + ".partial")
    print(f"downloading {url}", flush=True)
    try:
        with urllib.request.urlopen(url, timeout=60) as response, partial.open("wb") as out:  # noqa: S310 (pinned https URLs)
            shutil.copyfileobj(response, out, _CHUNK)
        try:
            verify(partial, sha256)
        except ChecksumMismatch as mismatch:  # name the download, not the deleted .partial
            raise ChecksumMismatch(url, sha256, mismatch.actual) from None
    except urllib.error.HTTPError as error:
        error.close()
        partial.unlink(missing_ok=True)
        raise OSError(f"{url}: HTTP {error.code} {error.reason}") from None
    except BaseException:
        partial.unlink(missing_ok=True)
        raise
    partial.replace(archive)
    return archive


def _check_zip_member(name: str, archive: Path) -> None:
    path = PurePosixPath(name.replace("\\", "/"))
    if path.is_absolute() or ".." in path.parts or (path.parts and ":" in path.parts[0]):
        raise UnsafeArchive(f"{archive.name}: the member {name!r} leads out of the archive")


def _extract(archive: Path, into: Path) -> None:
    if archive.name.endswith(".zip"):
        with zipfile.ZipFile(archive) as bundle:
            for member in bundle.infolist():
                _check_zip_member(member.filename, archive)
            bundle.extractall(into)  # noqa: S202 (every member checked above)
    else:
        with tarfile.open(archive) as bundle:
            # "data" refuses absolute paths, `..`, links leading out and device files.
            bundle.extractall(into, filter="data")


def _root(extracted: Path, marker: str, archive: Path) -> Path:
    """The shallowest folder of the extracted archive that holds `marker`."""
    folders = [extracted, *(p for p in extracted.rglob("*") if p.is_dir() and not p.is_symlink())]
    for folder in sorted(folders, key=lambda p: len(p.parts)):
        if (folder / marker).is_file():
            return folder
    raise FileNotFoundError(f"{archive.name}: no {marker} in the archive")


def _stamp(dest: Path, engine: Engine) -> Path:
    return dest / ".cache" / f"{engine}.laid-out"


def _lay_out(
    engine: Engine, pin: dict[str, Any], dest: Path, platform: Platform, cache: Path
) -> None:
    marker = _marker(engine, platform)
    target = dest / engine
    stamp = _stamp(dest, engine)
    sha256 = str(pin["sha256"]).lower()
    if (target / marker).is_file() and stamp.is_file() and stamp.read_text().strip() == sha256:
        return  # already this pin
    archive = _download(str(pin["url"]), sha256, cache)
    for stale in dest.glob(f".{engine}-*"):  # left by a fetch that was killed midway
        shutil.rmtree(stale, ignore_errors=True)
    work = Path(tempfile.mkdtemp(prefix=f".{engine}-", dir=dest))
    try:
        _extract(archive, work / "x")
        root = _root(work / "x", marker, archive)
        stamp.unlink(missing_ok=True)
        if target.is_symlink():
            target.unlink()  # a developer's own build linked here: replaced, never followed
        elif target.exists():
            shutil.rmtree(target)  # a new pin replaces every file of the old one
        root.replace(target)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    stamp.write_text(sha256 + "\n")
    print(f"{engine}: {target}", flush=True)


def fetch(
    manifest: dict[str, Any],
    dest: Path,
    platform: Platform,
    only: Collection[str] = ("llama", "whisper"),
) -> None:
    """Lay out `only` (in manifest order) for `platform` under `dest`."""
    unknown = sorted(set(only) - set(ENGINES))
    if unknown:
        raise ValueError(f"unknown engines {unknown}: choose from {', '.join(ENGINES)}")
    dest.mkdir(parents=True, exist_ok=True)
    cache = dest / ".cache"
    for engine in ENGINES:
        if engine in only:
            _lay_out(engine, manifest[engine][platform], dest, platform, cache)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="engines.py", description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    fetching = commands.add_parser("fetch", help="download, verify and lay out the engines")
    fetching.add_argument("--dest", type=Path, required=True, help="e.g. .engines")
    fetching.add_argument("--platform", choices=PLATFORMS, help="default: this computer's")
    fetching.add_argument(
        "--only", default="llama,whisper", help="comma-separated: llama, whisper, python"
    )
    fetching.add_argument("--manifest", type=Path, default=REPO / "engines.toml")
    args = parser.parse_args(argv)
    only = [name.strip() for name in args.only.split(",") if name.strip()]
    unknown = sorted(set(only) - set(ENGINES))
    if unknown or not only:
        parser.error(f"--only: choose from {', '.join(ENGINES)}")
    fetch(load_manifest(args.manifest), args.dest, args.platform or current_platform(), only)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
