"""`scripts/bundle_backend.py`: assembles the all-in-one app's `backend/` (`just bundle-local`).

All offline, and nothing real runs:
- CPython is a fake python-build-standalone `install_only` archive built here: a top-level
  `python/`, laid out as on this computer's system, with its links. Its interpreter runs only
  `-m compileall` (with the test's own Python); anything else exits with an error, so `assemble`
  can never ask it for paths and get this computer's own folders back;
- `uv` is a stub script that records its arguments, its folder and the requirements it is given,
  and acts like uv: `export` writes a locked requirements file, `build` a wheel, `pip install`
  "installs" a fake package into site-packages and, with `--compile-bytecode`, compiles it the way
  uv does (hash-based when `SOURCE_DATE_EPOCH` is set, checked with the real uv 0.13). Both ways
  of finding uv point at it: the `UV` variable (which `uv run` sets) and `PATH`;
- `main` runs with `engines.py` replaced: it "fetches" the pinned CPython into the engines
  folder's cache, under its SHA-256, as the real one does;
- the `*.dist-info` folders are shaped like those of the api's real dependencies (`uv export
  --package vt-api --no-dev`): metadata 2.4 with `License-Expression`, older wheels with `License`
  or only classifiers, licence texts in `licenses/` or at the top of the folder.

Spec: "How the api is packaged", "Build, CI and development" -> Licences, Anti-goals ("The
installer carries GPL code").
"""

import ast
import hashlib
import io
import json
import os
import shlex
import sys
import tarfile
import tempfile
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import bundle_backend
import pytest

REPO = Path(__file__).resolve().parents[2]
WINDOWS = sys.platform == "win32"
HOST_PLATFORM = "windows-x86_64" if WINDOWS else "linux-x86_64"

# Where python-build-standalone keeps things inside its archive, on this computer's system.
STDLIB = "python/Lib" if WINDOWS else "python/lib/python3.14"
SITE_PACKAGES = f"{STDLIB}/site-packages"
INTERPRETER = "python/python.exe" if WINDOWS else "python/bin/python3.14"
PYTHON_LICENCE = "python/LICENSE.txt" if WINDOWS else f"{STDLIB}/LICENSE.txt"
# What the Rust shell runs (apps/desktop/src-tauri/src/local/command.rs).
LAUNCHED = "python/python.exe" if WINDOWS else "python/bin/python3"
LIBPYTHON = "python/lib/libpython3.14.so.1.0"
# The links python-build-standalone ships (about a thousand, most of them in share/terminfo).
INTERPRETER_LINKS: dict[str, str] = (
    {}
    if WINDOWS
    else {
        "python/bin/python3": "python3.14",
        "python/bin/python": "python3.14",
        "python/lib/libpython3.14.so": "libpython3.14.so.1.0",
        "python/share/man/man1/python3.1": "python3.14.1",
        "python/share/terminfo/E/Eterm-color": "Eterm",
    }
)

NOT_RUNNABLE = b"MZ: a fake CPython for Windows, which never runs"
PSF_LICENCE = "PSF LICENSE AGREEMENT FOR PYTHON 3.14 (the fake archive's copy)"
GUARD = """\
import os, sys
args = sys.argv[1:]
while args and args[0].startswith("-") and args[0] != "-m":
    args = args[2:] if args[0] in ("-X", "-W") else args[1:]
if args[:2] != ["-m", "compileall"]:
    print("a fake CPython: it runs only -m compileall", file=sys.stderr)
    sys.exit(97)
os.execv(sys.executable, [sys.executable, "-I", *args])
"""


def _fake_interpreter() -> bytes:
    """The fake CPython's interpreter: on Linux a script that runs `-m compileall` with the
    test's own Python and refuses anything else."""
    if WINDOWS:
        return NOT_RUNNABLE
    guard = shlex.quote(GUARD)
    return f'#!/bin/sh\nexec {shlex.quote(sys.executable)} -I -c {guard} "$@"\n'.encode()


# ---------------------------------------------------------------- the fake CPython archive


def _cpython_files() -> dict[str, bytes]:
    """A python-build-standalone `install_only` CPython, small: the parts `assemble` keeps and
    the parts it removes."""
    files = {
        INTERPRETER: _fake_interpreter(),
        PYTHON_LICENCE: PSF_LICENCE.encode(),
        f"{STDLIB}/os.py": b"# os",
        # A library, not a test suite: it stays.
        f"{STDLIB}/unittest/__init__.py": b"# unittest",
        f"{STDLIB}/idlelib/__init__.py": b"",
        f"{STDLIB}/idlelib/idle.py": b"# the IDLE editor",
        f"{STDLIB}/tkinter/__init__.py": b"# Tk",
        f"{STDLIB}/ensurepip/__init__.py": b"",
        f"{STDLIB}/ensurepip/_bundled/pip-25.3-py3-none-any.whl": b"a wheel of pip",
        f"{STDLIB}/test/__init__.py": b"",
        f"{STDLIB}/test/test_os.py": b"# CPython's own test suite",
        f"{SITE_PACKAGES}/README.txt": b"This directory exists so that 3rd party packages can be "
        b"installed here.\n",
    }
    if not WINDOWS:
        files |= {
            LIBPYTHON: b"libpython, for programs that embed Python",
            "python/share/man/man1/python3.14.1": b".TH PYTHON",
            "python/share/terminfo/E/Eterm": b"a terminal description",
        }
    return files


def _tar_gz(
    path: Path,
    files: Mapping[str, bytes],
    links: Mapping[str, str] | None = None,
    hard_links: Mapping[str, str] | None = None,
) -> Path:
    """A gzipped tarball at `path`: a folder entry for each folder, files that can run, and
    `links` (name: target) as symbolic links, as python-build-standalone ships them."""
    folders = sorted(
        {str(up) for name in files for up in Path(name).parents if up.name not in ("", "..")}
    )
    with tarfile.open(path, mode="w:gz") as archive:
        for name in folders:
            folder = tarfile.TarInfo(Path(name).as_posix())
            folder.type = tarfile.DIRTYPE
            folder.mode = 0o755
            archive.addfile(folder)
        for name, content in files.items():
            file = tarfile.TarInfo(name)
            file.size = len(content)
            file.mode = 0o755
            archive.addfile(file, io.BytesIO(content))
        for kind, entries in ((tarfile.SYMTYPE, links), (tarfile.LNKTYPE, hard_links)):
            for name, target in (entries or {}).items():
                link = tarfile.TarInfo(name)
                link.type = kind
                link.linkname = target
                archive.addfile(link)
    return path


def _cpython_archive(tmp_path: Path, files: Mapping[str, bytes] | None = None) -> Path:
    return _tar_gz(
        tmp_path / "cpython-3.14.10+20261110-x86_64-install_only_stripped.tar.gz",
        _cpython_files() if files is None else files,
        INTERPRETER_LINKS,
    )


# ---------------------------------------------------------------- the stub uv

# What the stub "installs" into site-packages on `uv pip install`.
INSTALLED: dict[str, str] = {
    "fakepkg/__init__.py": "VALUE = 1\n",
    "fakepkg/tests/__init__.py": "",
    "fakepkg/tests/test_value.py": "def test_value() -> None: ...\n",
    # A sloppy package's top-level `tests` package
    "tests/__init__.py": "",
    "fakepkg-1.0.dist-info/METADATA": (
        "Metadata-Version: 2.4\nName: fakepkg\nVersion: 1.0\nLicense-Expression: MIT\n"
    ),
    "fakepkg-1.0.dist-info/RECORD": "",
    "fakepkg-1.0.dist-info/licenses/LICENSE": "MIT License, the fakepkg authors\n",
}

# What the stub's `uv export` writes: the lock's hashes included.
EXPORTED = "fakepkg==1.0 \\\n    --hash=sha256:" + "0" * 64 + "\n"

STUB = """\
import compileall
import json
import os
import sys
from pathlib import Path

config = json.loads(Path(__file__).with_name("uv.json").read_text(encoding="utf-8"))
argv = sys.argv[1:]


def option(*names):
    for index, argument in enumerate(argv):
        for name in names:
            if argument == name and index + 1 < len(argv):
                return argv[index + 1]
            if argument.startswith(name + "="):
                return argument[len(name) + 1 :]
    return None


pip_install = any(argv[i : i + 2] == ["pip", "install"] for i in range(len(argv)))
record = {"argv": argv, "cwd": os.getcwd(), "requirements": None}
if pip_install and option("-r", "--requirements", "--requirement"):
    record["requirements"] = Path(option("-r", "--requirements", "--requirement")).read_text(
        encoding="utf-8"
    )
with Path(config["calls"]).open("a", encoding="utf-8") as calls:
    calls.write(json.dumps(record) + "\\n")
if config["exit_code"]:
    print("error: the stub uv was told to fail", file=sys.stderr)
    sys.exit(config["exit_code"])
if pip_install:
    site = Path(config["site_packages"])
    for name, text in config["installs"].items():
        (site / name).parent.mkdir(parents=True, exist_ok=True)
        (site / name).write_text(text, encoding="utf-8")
    if "--compile-bytecode" in argv or "--compile" in argv:
        # As uv does: compileall's default mode, hash-based when SOURCE_DATE_EPOCH is set.
        compileall.compile_dir(str(site), quiet=1)
elif "export" in argv:
    output = option("-o", "--output-file")
    if output is None:
        print(config["exported"], end="")
    else:
        Path(output).write_text(config["exported"], encoding="utf-8")
elif "build" in argv:
    out_dir, package = option("-o", "--out-dir"), option("--package")
    if out_dir is None or package is None:
        print("the stub uv builds only with --package and --out-dir", file=sys.stderr)
        sys.exit(2)
    Path(out_dir).mkdir(parents=True, exist_ok=True)
    wheel = package.replace("-", "_") + "-0.1.0-py3-none-any.whl"
    (Path(out_dir) / wheel).write_bytes(b"a wheel")
"""


def _is_pip_install(argv: Sequence[str]) -> bool:
    return any(list(argv[i : i + 2]) == ["pip", "install"] for i in range(len(argv)))


@dataclass
class Uv:
    """The stub standing in for uv."""

    calls_file: Path

    @property
    def records(self) -> list[dict[str, Any]]:
        """Every run, in order: its `argv`, its `cwd`, and the `requirements` text it was given."""
        if not self.calls_file.exists():
            return []
        lines = self.calls_file.read_text(encoding="utf-8").splitlines()
        return [json.loads(line) for line in lines]

    @property
    def calls(self) -> list[list[str]]:
        """The arguments of every run, in order."""
        return [record["argv"] for record in self.records]

    def pip_installs(self) -> list[list[str]]:
        return [argv for argv in self.calls if _is_pip_install(argv)]


def _stub_uv(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    site_packages: Path,
    exit_code: int = 0,
    installs: Mapping[str, str] = INSTALLED,
) -> Uv:
    """Puts the stub where `assemble` looks for uv: the `UV` variable and the front of `PATH`."""
    folder = tmp_path / "stub-uv"
    folder.mkdir()
    script = folder / "stub_uv.py"
    script.write_text(STUB, encoding="utf-8")
    calls = tmp_path / "uv-calls.jsonl"
    config = {
        "calls": str(calls),
        "exit_code": exit_code,
        "site_packages": str(site_packages),
        "installs": dict(installs),
        "exported": EXPORTED,
    }
    (folder / "uv.json").write_text(json.dumps(config), encoding="utf-8")
    if WINDOWS:
        uv = folder / "uv.cmd"
        uv.write_text(f'@"{sys.executable}" -I "{script}" %*\r\n', encoding="utf-8")
    else:
        uv = folder / "uv"
        command = f"{shlex.quote(sys.executable)} -I {shlex.quote(str(script))}"
        uv.write_text(f'#!/bin/sh\nexec {command} "$@"\n', encoding="utf-8")
        uv.chmod(0o755)
    monkeypatch.setenv("UV", str(uv))
    monkeypatch.setenv("PATH", f"{folder}{os.pathsep}{os.environ.get('PATH', '')}")
    return Uv(calls)


def _values(argv: Sequence[str], *names: str) -> list[str]:
    """The values given to the option `names` (`--name value` or `--name=value`)."""
    values: list[str] = []
    for index, argument in enumerate(argv):
        for name in names:
            if argument == name and index + 1 < len(argv):
                values.append(argv[index + 1])
            elif argument.startswith(f"{name}="):
                values.append(argument.removeprefix(f"{name}="))
    return values


def _option(argv: Sequence[str], *names: str) -> str:
    """The one value given to the option `names`."""
    values = _values(argv, *names)
    assert len(values) == 1, (names, argv)
    return values[0]


@dataclass
class Inputs:
    """What `just bundle-local` hands `assemble`: the locked requirements and the two wheels."""

    requirements: Path
    wheels: list[Path]


@pytest.fixture
def inputs(tmp_path: Path) -> Inputs:
    requirements = tmp_path / "requirements.txt"
    requirements.write_text("fakepkg==1.0\n", encoding="utf-8")
    dist = tmp_path / "dist"
    dist.mkdir()
    wheels = [dist / "vt_contracts-0.1.0-py3-none-any.whl", dist / "vt_api-0.1.0-py3-none-any.whl"]
    for wheel in wheels:
        wheel.write_bytes(b"a wheel")
    return Inputs(requirements, wheels)


def _assemble(dest: Path, archive: Path, inputs: Inputs) -> None:
    bundle_backend.assemble(
        dest=dest, python_archive=archive, wheels=inputs.wheels, requirements=inputs.requirements
    )


# ---------------------------------------------------------------- assemble


def test_assemble_layout(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs) -> None:
    dest = tmp_path / "src-tauri" / "backend"
    uv = _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)

    _assemble(dest, _cpython_archive(tmp_path), inputs)

    # dest/python/ is the CPython of the archive, and Tauri can run the interpreter it launches.
    launched = dest / LAUNCHED
    assert launched.is_file()
    if not WINDOWS:
        assert os.access(launched, os.X_OK)
    stdlib = dest / STDLIB
    assert (stdlib / "os.py").read_bytes() == b"# os"
    assert (stdlib / "unittest" / "__init__.py").is_file()
    # What the app never uses is gone: the GUI, the pip installer, CPython's tests.
    for removed in ("idlelib", "tkinter", "ensurepip", "test"):
        assert not (stdlib / removed).exists(), removed

    # One install of the locked requirements and the two wheels, into that CPython, as they are
    # (the requirements are already the whole locked set).
    [install] = uv.pip_installs()
    python = Path(_option(install, "--python", "-p"))
    if WINDOWS:
        assert python.resolve() == launched.resolve()
    else:  # the interpreter, under one of its names
        assert python.parent.resolve() == launched.parent.resolve()
        assert python.name in ("python", "python3", "python3.14")
    assert "--no-deps" in install
    requirements = _option(install, "-r", "--requirements", "--requirement")
    assert Path(requirements).resolve() == inputs.requirements.resolve()
    wheels = sorted(Path(argument).resolve() for argument in install if argument.endswith(".whl"))
    assert wheels == sorted(wheel.resolve() for wheel in inputs.wheels)

    site = dest / SITE_PACKAGES
    assert (site / "fakepkg" / "__init__.py").read_text(encoding="utf-8") == "VALUE = 1\n"
    assert (site / "fakepkg-1.0.dist-info" / "METADATA").is_file()
    # The packages' own test suites are gone too.
    assert not (site / "fakepkg" / "tests").exists()
    assert not (site / "tests").exists()
    # The bytecode is compiled at build time: by uv, or by the script after the install.
    compiled = {"--compile-bytecode", "--compile"} & set(install)
    assert compiled or list((site / "fakepkg").rglob("*.pyc"))


def test_assemble_replaces_the_backend_of_an_earlier_build(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs
) -> None:
    """A package dropped from the lock must not ship because an older build left it there."""
    dest = tmp_path / "backend"
    old_package = dest / SITE_PACKAGES / "oldpkg"
    old_package.mkdir(parents=True)
    (old_package / "__init__.py").write_text("# from an earlier build", encoding="utf-8")
    (dest / "python" / "stale.txt").write_text("from an earlier build", encoding="utf-8")
    _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)

    _assemble(dest, _cpython_archive(tmp_path), inputs)

    assert not old_package.exists()
    assert not (dest / "python" / "stale.txt").exists()
    assert (dest / LAUNCHED).is_file()
    assert (dest / SITE_PACKAGES / "fakepkg" / "__init__.py").is_file()


def _pyc_flags(pyc: Path) -> int:
    """PEP 552: bit 0 set means checked by a hash of the source, not by its modification time."""
    return int.from_bytes(pyc.read_bytes()[4:8], "little")


@pytest.mark.skipif(WINDOWS, reason="the fake interpreter that compiles is a shell script")
def test_assemble_compiles_bytecode_that_survives_the_installers_copy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs
) -> None:
    """Measured on the first real bundle: Tauri copies the resources with new modification times,
    so every timestamp-checked .pyc went stale in the .deb, .rpm and AppImage, and importing the
    api from the AppImage tree took 4.5 to 6.5 s instead of 2.5 s, compiling everything again on
    each start (an installed app cannot write its bytecode). python-build-standalone's
    install_only archive ships the standard library without bytecode (3 .pyc in 4607 files).
    Hash-based bytecode (PEP 552) does not look at times: with uv, `SOURCE_DATE_EPOCH` set; for
    the standard library, `compileall --invalidation-mode checked-hash` or `unchecked-hash`."""
    dest = tmp_path / "backend"
    _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)

    _assemble(dest, _cpython_archive(tmp_path), inputs)

    for source in (
        dest / STDLIB / "os.py",
        dest / STDLIB / "unittest" / "__init__.py",
        dest / SITE_PACKAGES / "fakepkg" / "__init__.py",
    ):
        cache = source.parent / "__pycache__"
        pycs = [p for p in cache.glob(f"{source.stem}.*.pyc") if ".opt-" not in p.name]
        assert pycs, f"no bytecode for {source.relative_to(dest)}"
        for pyc in pycs:
            assert _pyc_flags(pyc) & 1, f"{pyc.relative_to(dest)} is checked by time"


@pytest.mark.skipif(WINDOWS, reason="python-build-standalone ships no links for Windows")
def test_assemble_leaves_no_links_for_tauri_to_copy_whole(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs
) -> None:
    """Measured on the first real bundle: Tauri's bundler copies a symbolic link as a whole file,
    so the AppImage held the 31 MB interpreter three times (python, python3, python3.14) and the
    33 MB libpython twice: the installed backend was 400 MB for a 305 MB `python/`. The Rust shell
    runs `python/bin/python3` (local/command.rs): that one is the interpreter, as a file."""
    dest = tmp_path / "backend"
    _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)

    _assemble(dest, _cpython_archive(tmp_path), inputs)

    links = sorted(p.relative_to(dest).as_posix() for p in dest.rglob("*") if p.is_symlink())
    assert links == []
    launched = dest / LAUNCHED
    assert launched.is_file()
    assert os.access(launched, os.X_OK)
    # and no link became a copy of a big file
    files = [p for p in dest.rglob("*") if p.is_file()]
    for content in (_fake_interpreter(), b"libpython, for programs that embed Python"):
        copies = [p.relative_to(dest).as_posix() for p in files if p.read_bytes() == content]
        assert len(copies) <= 1, copies


def test_assemble_fails_when_uv_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs
) -> None:
    dest = tmp_path / "backend"
    uv = _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES, exit_code=2)

    with pytest.raises(Exception, match="uv"):
        _assemble(dest, _cpython_archive(tmp_path), inputs)

    assert uv.calls  # it did run, and its failure stopped the build


@pytest.mark.parametrize(
    "layout",
    [
        pytest.param("cpython/", id="no-python-folder"),
        # python-build-standalone's "full" archives keep the installation in python/install/
        pytest.param("python/install/", id="full-archive"),
    ],
)
def test_assemble_refuses_an_archive_that_is_not_an_install_only_cpython(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, inputs: Inputs, layout: str
) -> None:
    dest = tmp_path / "backend"
    uv = _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)
    files = {
        layout + name.removeprefix("python/"): content for name, content in _cpython_files().items()
    }
    links = {
        layout + name.removeprefix("python/"): target for name, target in INTERPRETER_LINKS.items()
    }
    archive = _tar_gz(tmp_path / "not-install-only.tar.gz", files, links)

    with pytest.raises(Exception, match="python"):
        _assemble(dest, archive, inputs)

    assert uv.calls == []


@pytest.mark.parametrize(
    ("member", "kind", "target"),
    [
        pytest.param("../evil", tarfile.REGTYPE, "", id="parent"),
        pytest.param("python/../../evil", tarfile.REGTYPE, "", id="parent-inside"),
        pytest.param("python/evil", tarfile.SYMTYPE, "../../evil", id="relative-link"),
        pytest.param("python/evil", tarfile.SYMTYPE, "/etc/passwd", id="absolute-link"),
        # to a file that exists, so only a check (not a missing target) can stop it
        pytest.param("python/evil", tarfile.LNKTYPE, "{outside}", id="hard-link"),
    ],
)
def test_assemble_refuses_archive_members_leading_out(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    inputs: Inputs,
    member: str,
    kind: bytes,
    target: str,
) -> None:
    """As `engines.py` does: an archive never writes outside the folder it is extracted into."""
    # A temporary folder the script may extract into is under tmp_path too, so the check below
    # sees whatever lands next to it.
    (tmp_path / "tmp").mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path / "tmp"))
    dest = tmp_path / "work" / "backend"
    uv = _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)
    outside = tmp_path / "outside.txt"
    outside.write_text("a file outside the archive", encoding="utf-8")
    files = _cpython_files()
    links = dict(INTERPRETER_LINKS)
    hard_links: dict[str, str] = {}
    match kind:
        case tarfile.SYMTYPE:
            links[member] = target
        case tarfile.LNKTYPE:
            hard_links[member] = target.format(outside=outside)
        case _:
            files[member] = b"outside"
    # Named so that only the refused member can put "evil" in the error.
    archive = _tar_gz(tmp_path / "cpython-leading-out.tar.gz", files, links, hard_links)

    with pytest.raises(Exception, match="evil"):
        _assemble(dest, archive, inputs)

    assert list(tmp_path.rglob("evil")) == []
    assert uv.calls == []


# ---------------------------------------------------------------- licence_report


def _dist_info(
    site: Path,
    folder: str,
    headers: Sequence[tuple[str, str]],
    files: Mapping[str, str] | None = None,
) -> Path:
    """A `*.dist-info` folder in `site`: METADATA with `headers` and a long description, a
    RECORD, and `files` (path inside the folder: text)."""
    info = site / folder
    info.mkdir(parents=True)
    metadata = "Metadata-Version: 2.4\n" + "".join(f"{key}: {value}\n" for key, value in headers)
    # The long description is no licence, whatever it says.
    metadata += "\nUnlike GPL-3.0-or-later projects, this one is not copyleft.\n"
    (info / "METADATA").write_text(metadata, encoding="utf-8")
    (info / "RECORD").write_text("RECORD: not a licence\n", encoding="utf-8")
    for name, text in (files or {}).items():
        (info / name).parent.mkdir(parents=True, exist_ok=True)
        (info / name).write_text(text, encoding="utf-8")
    return info


def test_licence_report_reads_metadata(tmp_path: Path) -> None:
    site = tmp_path / "site-packages"
    (site / "dotenv").mkdir(parents=True)  # a package, not a distribution
    (site / "README.txt").write_text("not a distribution", encoding="utf-8")
    # License-Expression wins over License and the classifiers (metadata 2.4).
    _dist_info(
        site,
        "cryptography-50.0.2.dist-info",
        [
            ("Name", "cryptography"),
            ("Version", "50.0.2"),
            ("License-Expression", "Apache-2.0 OR BSD-3-Clause"),
            ("License", "Dual licensed"),
            ("Classifier", "License :: OSI Approved :: Apache Software License"),
        ],
    )
    # Then License. The name is the one in METADATA, not the folder's normalised one.
    _dist_info(
        site,
        "python_dotenv-1.2.4.dist-info",
        [
            ("Name", "python-dotenv"),
            ("Version", "1.2.4"),
            ("License", "BSD-3-Clause"),
            ("Classifier", "License :: OSI Approved :: BSD License"),
        ],
    )
    # Then the licence classifiers, in their order, joined by "; ".
    _dist_info(
        site,
        "jaraco.classes-3.4.0.dist-info",
        [
            ("Name", "jaraco.classes"),
            ("Version", "3.4.0"),
            ("Classifier", "Development Status :: 5 - Production/Stable"),
            ("Classifier", "License :: OSI Approved :: MIT License"),
            ("Classifier", "Programming Language :: Python :: 3"),
            ("Classifier", "License :: OSI Approved :: Apache Software License"),
        ],
    )
    # sqlcipher3 declares no licence at all: it is still in the report.
    _dist_info(site, "sqlcipher3-0.6.4.dist-info", [("Name", "sqlcipher3"), ("Version", "0.6.4")])

    report = bundle_backend.licence_report(site)

    licences = dict(report)
    assert sorted(licences) == ["cryptography", "jaraco.classes", "python-dotenv", "sqlcipher3"]
    assert len(report) == 4  # one entry per distribution
    assert licences["cryptography"] == "Apache-2.0 OR BSD-3-Clause"
    assert licences["python-dotenv"] == "BSD-3-Clause"
    assert licences["jaraco.classes"] == (
        "License :: OSI Approved :: MIT License; License :: OSI Approved :: Apache Software License"
    )
    bundle_backend.check_no_gpl(report)  # the long descriptions' "GPL" is not read


def test_licence_report_takes_an_empty_or_unknown_license_as_none(tmp_path: Path) -> None:
    """Older setuptools wrote `License: UNKNOWN` (or nothing) and put the licence in the
    classifiers: a GPL classifier behind it must not slip through."""
    site = tmp_path / "site-packages"
    _dist_info(
        site,
        "old_copyleft-1.0.dist-info",
        [
            ("Name", "old-copyleft"),
            ("Version", "1.0"),
            ("License", "UNKNOWN"),
            ("Classifier", "License :: OSI Approved :: GNU General Public License v3 (GPLv3)"),
        ],
    )
    _dist_info(
        site,
        "old_permissive-1.0.dist-info",
        [
            ("Name", "old-permissive"),
            ("Version", "1.0"),
            ("License", ""),
            ("Classifier", "License :: OSI Approved :: MIT License"),
        ],
    )

    report = bundle_backend.licence_report(site)

    assert dict(report) == {
        "old-copyleft": "License :: OSI Approved :: GNU General Public License v3 (GPLv3)",
        "old-permissive": "License :: OSI Approved :: MIT License",
    }
    with pytest.raises(bundle_backend.GplFound, match="old-copyleft"):
        bundle_backend.check_no_gpl(report)


# ---------------------------------------------------------------- check_no_gpl


@pytest.mark.parametrize(
    "licence",
    [
        pytest.param("GPL-3.0-or-later", id="spdx-3-or-later"),
        pytest.param("GPL-2.0-only", id="spdx-2-only"),
        pytest.param("GPL-2.0+", id="spdx-deprecated-plus"),
        pytest.param("GPL-3.0", id="spdx-deprecated-bare"),
        pytest.param("MIT AND GPL-3.0-only", id="spdx-and"),
        pytest.param(
            "License :: OSI Approved :: GNU General Public License v3 (GPLv3)", id="classifier-v3"
        ),
        pytest.param(
            "License :: OSI Approved :: GNU General Public License v2 or later (GPLv2+)",
            id="classifier-v2-or-later",
        ),
        pytest.param(
            "License :: OSI Approved :: GNU General Public License (GPL)",
            id="classifier-unversioned",
        ),
        pytest.param(
            "License :: OSI Approved :: MIT License; "
            "License :: OSI Approved :: GNU General Public License v3 (GPLv3)",
            id="classifiers-joined",
        ),
        pytest.param("GPLv3", id="free-text"),
        pytest.param("GNU General Public License v3", id="free-text-long"),
        pytest.param("AGPL-3.0-or-later", id="spdx-agpl"),
        pytest.param(
            "License :: OSI Approved :: GNU Affero General Public License v3", id="classifier-agpl"
        ),
    ],
)
def test_check_no_gpl_refuses_gpl(licence: str) -> None:
    report = [("httpx2", "BSD-3-Clause"), ("copyleft-lib", licence), ("uvicorn", "BSD-3-Clause")]

    with pytest.raises(bundle_backend.GplFound) as found:
        bundle_backend.check_no_gpl(report)

    message = str(found.value)
    assert "copyleft-lib" in message
    assert "httpx2" not in message
    assert "uvicorn" not in message


@pytest.mark.parametrize(
    "licence",
    [
        # LGPL: a Python package is loaded as it is, never linked into the app.
        pytest.param("LGPL-3.0-or-later", id="spdx-lgpl-3-or-later"),
        pytest.param("LGPL-2.1-only", id="spdx-lgpl-2.1-only"),
        pytest.param("LGPLv3+", id="free-text-lgpl"),
        pytest.param(
            "License :: OSI Approved :: GNU Lesser General Public License v3 (LGPLv3)",
            id="classifier-lgpl",
        ),
        pytest.param(
            "License :: OSI Approved :: GNU Library or Lesser General Public License (LGPL)",
            id="classifier-library-lgpl",
        ),
        pytest.param("MIT", id="mit"),
        pytest.param("MIT-0", id="mit-0"),  # cffi
        pytest.param("Apache-2.0", id="apache"),
        pytest.param("BSD-3-Clause", id="bsd"),
        pytest.param("PSF-2.0", id="psf"),  # typing-extensions
        pytest.param("Apache-2.0 OR BSD-3-Clause", id="spdx-or"),  # cryptography
        pytest.param("MPL-2.0 AND MIT", id="mpl"),  # tqdm
        pytest.param("MIT License", id="free-text"),  # uvloop
        pytest.param(
            "License :: OSI Approved :: MIT License; "
            "License :: OSI Approved :: Apache Software License",
            id="classifiers-joined",
        ),
        pytest.param("", id="none-declared"),  # sqlcipher3
    ],
)
def test_check_no_gpl_lets_other_licences_pass(licence: str) -> None:
    bundle_backend.check_no_gpl([("httpx2", "BSD-3-Clause"), ("some-lib", licence)])


def test_gpl_found_names_every_offending_distribution() -> None:
    report = [
        ("first-copyleft", "GPL-2.0-only"),
        ("permissive", "MIT"),
        ("second-copyleft", "License :: OSI Approved :: GNU General Public License v3 (GPLv3)"),
    ]

    with pytest.raises(bundle_backend.GplFound) as found:
        bundle_backend.check_no_gpl(report)

    message = str(found.value)
    assert "first-copyleft" in message
    assert "second-copyleft" in message
    assert "permissive" not in message


def test_check_no_gpl_passes_an_empty_report() -> None:
    bundle_backend.check_no_gpl([])


@pytest.mark.parametrize(
    "licence",
    [
        pytest.param("GPL-2.0-or-later OR MIT", id="gpl-or-mit"),
        pytest.param("MIT OR GPL-3.0-only", id="mit-or-gpl"),
        pytest.param("(GPL-2.0-only OR MIT) AND BSD-3-Clause", id="choice-and-bsd"),
        pytest.param("LGPL-2.1-or-later OR GPL-2.0-or-later", id="lgpl-or-gpl"),
        # SPDX: AND binds tighter than OR, so this is MIT OR (GPL-2.0-only AND GPL-3.0-only)
        pytest.param("MIT OR GPL-2.0-only AND GPL-3.0-only", id="and-binds-tighter"),
    ],
)
def test_check_no_gpl_takes_the_permissive_side_of_a_choice(licence: str) -> None:
    """Ruling (Task 11 audit): a dual licence with a non-GPL choice passes; the app takes that
    one. A list of classifiers stays refused: it does not say whether it is a choice."""
    bundle_backend.check_no_gpl([("dual-lib", licence)])


@pytest.mark.parametrize(
    "licence",
    [
        pytest.param("GPL-2.0-only OR AGPL-3.0-only", id="copyleft-either-way"),
        pytest.param("(MIT OR GPL-2.0-only) AND GPL-3.0-only", id="choice-and-gpl"),
        pytest.param("MIT AND (GPL-2.0-only OR GPL-3.0-only)", id="mit-and-a-gpl-choice"),
        pytest.param("GPL-3.0-only OR (MIT AND GPL-2.0-only)", id="gpl-on-both-sides"),
    ],
)
def test_check_no_gpl_refuses_a_choice_with_no_way_out_of_the_gpl(licence: str) -> None:
    with pytest.raises(bundle_backend.GplFound, match="dual-lib"):
        bundle_backend.check_no_gpl([("dual-lib", licence)])


# ---------------------------------------------------------------- write_notices


def _engines(tmp_path: Path) -> Path:
    """`.engines/` as `just engines` lays it out: each engine's folder with its LICENSE, and the
    download cache, which holds no licence."""
    engines_dir = tmp_path / "engines"
    for engine, text in (
        ("llama", "MIT License, Copyright (c) the llama.cpp and ggml authors"),
        ("whisper", "MIT License, Copyright (c) the whisper.cpp and ggml authors"),
    ):
        (engines_dir / engine).mkdir(parents=True)
        (engines_dir / engine / "LICENSE").write_text(text, encoding="utf-8")
        (engines_dir / engine / f"{engine}-server").write_bytes(b"BINARY: not a licence")
    (engines_dir / ".cache").mkdir()
    (engines_dir / ".cache" / "llama.laid-out").write_text("0" * 64, encoding="utf-8")
    return engines_dir


def test_write_notices_includes_engine_licences(tmp_path: Path) -> None:
    dest = tmp_path / "backend"
    site = dest / SITE_PACKAGES
    # metadata 2.4: the texts in licenses/, nested ones too
    _dist_info(
        site,
        "python_dotenv-1.2.4.dist-info",
        [("Name", "python-dotenv"), ("License", "BSD-3-Clause")],
        {"licenses/LICENSE": "TEXT 1: python-dotenv's BSD licence"},
    )
    _dist_info(
        site,
        "httptools-0.9.0.dist-info",
        [("Name", "httptools"), ("License-Expression", "MIT")],
        {
            "licenses/LICENSE": "TEXT 2: httptools' MIT licence",
            "licenses/vendor/llhttp/LICENSE": "TEXT 3: llhttp's MIT licence, vendored",
        },
    )
    _dist_info(
        site,
        "tqdm-4.70.1.dist-info",
        [("Name", "tqdm"), ("License", "MPL-2.0 AND MIT")],
        {"licenses/LICENCE": "TEXT 4: tqdm's MPL and MIT licences"},
    )
    # older wheels: LICENSE* and COPYING* at the top of the dist-info folder
    _dist_info(
        site,
        "sniffio-1.3.1.dist-info",
        [("Name", "sniffio"), ("License", "MIT OR Apache-2.0")],
        {"LICENSE.MIT": "TEXT 5: sniffio's MIT licence", "LICENSE.APACHE2": "TEXT 6: Apache"},
    )
    _dist_info(
        site,
        "zlib_pkg-1.0.dist-info",
        [("Name", "zlib-pkg"), ("License", "Zlib")],
        {"COPYING": "TEXT 7: zlib-pkg's zlib licence"},
    )
    report = [
        ("python-dotenv", "BSD-3-Clause"),
        ("httptools", "MIT"),
        ("tqdm", "MPL-2.0 AND MIT"),
        ("sniffio", "MIT OR Apache-2.0"),
        ("zlib-pkg", "Zlib"),
    ]

    bundle_backend.write_notices(dest=dest, report=report, engines_dir=_engines(tmp_path))

    notices = (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    for number in range(1, 8):
        assert f"TEXT {number}:" in notices, number
    for distribution, licence in report:  # each text says whose it is
        assert distribution in notices
        assert licence in notices
    assert "the llama.cpp and ggml authors" in notices
    assert "the whisper.cpp and ggml authors" in notices
    # licence texts only
    assert "RECORD: not a licence" not in notices
    assert "BINARY: not a licence" not in notices


def test_write_notices_includes_the_python_licence(tmp_path: Path) -> None:
    """The spec's notices list CPython (PSF): its LICENSE.txt ships in `python/`."""
    dest = tmp_path / "backend"
    (dest / SITE_PACKAGES).mkdir(parents=True)
    (dest / PYTHON_LICENCE).write_text(PSF_LICENCE, encoding="utf-8")

    bundle_backend.write_notices(dest=dest, report=[], engines_dir=_engines(tmp_path))

    assert PSF_LICENCE in (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")


def test_write_notices_survives_a_licence_that_is_not_utf8(tmp_path: Path) -> None:
    """Some older packages ship a Latin-1 LICENSE: the build must not stop on it."""
    dest = tmp_path / "backend"
    info = _dist_info(
        dest / SITE_PACKAGES, "latin_pkg-1.0.dist-info", [("Name", "latin-pkg"), ("License", "MIT")]
    )
    (info / "LICENSE").write_bytes(b"MIT License, Copyright (c) 2020 J\xf6rg M\xfcller")

    bundle_backend.write_notices(
        dest=dest, report=[("latin-pkg", "MIT")], engines_dir=_engines(tmp_path)
    )

    notices = (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    assert "latin-pkg" in notices
    assert "Copyright (c) 2020 J" in notices


def test_write_notices_includes_notice_files(tmp_path: Path) -> None:
    """Apache-2.0 (section 4d) asks for a package's NOTICE to ship with it: at the top of an older
    wheel's dist-info folder, or in `licenses/`."""
    dest = tmp_path / "backend"
    site = dest / SITE_PACKAGES
    _dist_info(
        site,
        "old_apache-1.0.dist-info",
        [("Name", "old-apache"), ("License", "Apache-2.0")],
        {"LICENSE": "Apache License, Version 2.0", "NOTICE": "TEXT N1: old-apache's NOTICE"},
    )
    _dist_info(
        site,
        "new_apache-1.0.dist-info",
        [("Name", "new-apache"), ("License-Expression", "Apache-2.0")],
        {"licenses/LICENSE": "Apache License, Version 2.0", "licenses/NOTICE": "TEXT N2: NOTICE"},
    )
    report = [("old-apache", "Apache-2.0"), ("new-apache", "Apache-2.0")]

    bundle_backend.write_notices(dest=dest, report=report, engines_dir=_engines(tmp_path))

    notices = (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    assert "TEXT N1:" in notices
    assert "TEXT N2:" in notices


@pytest.mark.parametrize("engine", ["llama", "whisper"])
def test_write_notices_refuses_an_engine_without_its_licence(tmp_path: Path, engine: str) -> None:
    """llama.cpp, whisper.cpp and ggml are MIT: their notice must ship with them. whisper.cpp's
    Vulkan build is made in CI, so a step that forgets its LICENSE must stop the bundle, not drop
    the notice without a word."""
    dest = tmp_path / "backend"
    (dest / SITE_PACKAGES).mkdir(parents=True)
    engines_dir = _engines(tmp_path)
    (engines_dir / engine / "LICENSE").unlink()

    with pytest.raises(Exception, match=engine):
        bundle_backend.write_notices(dest=dest, report=[], engines_dir=engines_dir)


def test_write_notices_carries_the_openssl_and_sqlcipher_licences(tmp_path: Path) -> None:
    """The spec's notices list OpenSSL (Apache-2.0) and SQLCipher (BSD). Nothing in the bundle
    carries their texts (checked on the first real bundle): python-build-standalone's install_only
    archive holds only CPython's LICENSE.txt, with OpenSSL 3.5 built into the interpreter;
    sqlcipher3's wheel builds SQLCipher and OpenSSL 3.6 into its `_sqlite3` module and ships only
    its own zlib-style licence; cryptography's wheel builds OpenSSL in too. Zetetic holds
    SQLCipher's copyright."""
    dest = tmp_path / "backend"
    _dist_info(
        dest / SITE_PACKAGES,
        "sqlcipher3-0.6.4.dist-info",
        [("Name", "sqlcipher3"), ("Version", "0.6.4")],
        {"licenses/LICENSE": "Copyright (c) 2004-2007 Gerhard Haering (zlib-style)"},
    )
    (dest / PYTHON_LICENCE).write_text(PSF_LICENCE, encoding="utf-8")

    bundle_backend.write_notices(
        dest=dest, report=[("sqlcipher3", "")], engines_dir=_engines(tmp_path)
    )

    notices = (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8").lower()
    assert "openssl" in notices
    assert "apache license" in notices
    assert "zetetic" in notices


# ---------------------------------------------------------------- main


@dataclass
class Fetch:
    """One call of the replaced `engines.fetch`."""

    dest: Path
    platform: str
    only: tuple[str, ...]


def _fake_engines(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[Fetch]:
    """`engines.py` replaced. The manifest pins a fake CPython by its SHA-256 (in capitals, which
    `engines.py` accepts), and `fetch` puts it in the engines folder's cache under that digest, as
    the real one does, next to another archive. Returns the fetches, in order."""
    pins = tmp_path / "pins"
    pins.mkdir()
    pinned = _cpython_archive(pins).read_bytes()
    other_files = _cpython_files() | {f"{STDLIB}/os.py": b"# not the pinned CPython"}
    other = _tar_gz(pins / "other.tar.gz", other_files, INTERPRETER_LINKS).read_bytes()
    digest = hashlib.sha256(pinned).hexdigest()
    pin = {"url": "https://example.invalid/cpython.tar.gz", "sha256": digest.upper()}
    manifest = {"python": {"version": "3.14.10", HOST_PLATFORM: pin}}
    fetches: list[Fetch] = []

    def fetch(
        manifest: Mapping[str, Any],
        dest: Path,
        platform: str,
        only: Sequence[str] = ("llama", "whisper"),
    ) -> None:
        assert Path(dest).resolve().is_relative_to(tmp_path.resolve()), f"fetched into {dest}"
        fetches.append(Fetch(Path(dest), platform, tuple(only)))
        cache = Path(dest) / ".cache"
        cache.mkdir(parents=True, exist_ok=True)
        (cache / f"{digest}.tar.gz").write_bytes(pinned)
        (cache / f"{hashlib.sha256(other).hexdigest()}.tar.gz").write_bytes(other)

    monkeypatch.setattr("bundle_backend.engines.load_manifest", lambda path: manifest)
    monkeypatch.setattr("bundle_backend.engines.current_platform", lambda: HOST_PLATFORM)
    monkeypatch.setattr("bundle_backend.engines.fetch", fetch)
    return fetches


def _runs_in(record: Mapping[str, Any], project: Path) -> bool:
    """A uv command that works on `project`: run from it, or pointed at it."""
    folders = [record["cwd"], *_values(record["argv"], "--directory", "--project")]
    return any(Path(folder).resolve() == project for folder in folders)


def test_main_assembles_the_backend_from_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`just bundle-local`, step 2: the pinned CPython from the engines folder's cache, the lock
    exported (no dev tools, no workspace packages, with its hashes), the two wheels built, all
    installed into that CPython, the licences checked and gathered."""
    monkeypatch.chdir(tmp_path)  # run from anywhere, the uv commands still work on the repository
    engines_dir = _engines(tmp_path)
    fetches = _fake_engines(tmp_path, monkeypatch)
    dest = tmp_path / "backend"
    uv = _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES)

    status = bundle_backend.main(["--dest", str(dest), "--engines", str(engines_dir)])

    assert status == 0
    # CPython alone, into the engines folder, for this computer; the archive laid out is the
    # pinned one, found in the cache by its digest.
    assert [(f.dest.resolve(), f.platform, set(f.only)) for f in fetches] == [
        (engines_dir.resolve(), HOST_PLATFORM, {"python"})
    ]
    assert (dest / STDLIB / "os.py").read_bytes() == b"# os"

    records = uv.records
    [export] = [record for record in records if "export" in record["argv"]]
    builds = [record for record in records if "build" in record["argv"]]
    [install] = [record for record in records if _is_pip_install(record["argv"])]
    argv = export["argv"]
    assert _option(argv, "--package") == "vt-api"
    assert "--no-dev" in argv
    assert "--no-emit-workspace" in argv  # vt-api and vt-contracts come as the two wheels
    assert {"--frozen", "--locked"} & set(argv)  # the lock as it is, never re-resolved
    # Every downloaded package is checked against the lock's hashes: `uv pip install --no-deps`
    # takes hashed requirements beside the two unhashed local wheels, and refuses a wrong hash
    # (both checked with uv 0.13 on the real export).
    assert "--no-hashes" not in argv
    assert sorted(_option(build["argv"], "--package") for build in builds) == [
        "vt-api",
        "vt-contracts",
    ]
    for record in (export, *builds):
        assert _runs_in(record, REPO), record
    # The install takes what the export wrote and what the builds made, after them.
    assert install["requirements"] == EXPORTED
    wheels = sorted(Path(arg).name for arg in install["argv"] if arg.endswith(".whl"))
    assert wheels == ["vt_api-0.1.0-py3-none-any.whl", "vt_contracts-0.1.0-py3-none-any.whl"]
    assert records.index(install) > max(records.index(record) for record in (export, *builds))
    # Then the notices, with the engines' licences.
    notices = (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
    assert "fakepkg" in notices
    assert "the llama.cpp and ggml authors" in notices
    assert "the whisper.cpp and ggml authors" in notices


def test_main_stops_when_a_bundled_package_is_gpl(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The check reads what was installed into the bundle, not the developer's environment."""
    monkeypatch.chdir(tmp_path)
    engines_dir = _engines(tmp_path)
    _fake_engines(tmp_path, monkeypatch)
    dest = tmp_path / "backend"
    copyleft = INSTALLED | {
        "copyleft-2.0.dist-info/METADATA": (
            "Metadata-Version: 2.4\nName: copyleft\nVersion: 2.0\n"
            "License-Expression: GPL-3.0-only\n"
        ),
    }
    _stub_uv(tmp_path, monkeypatch, site_packages=dest / SITE_PACKAGES, installs=copyleft)

    with pytest.raises(bundle_backend.GplFound, match="copyleft"):
        bundle_backend.main(["--dest", str(dest), "--engines", str(engines_dir)])


# ---------------------------------------------------------------- the script


def test_the_script_needs_only_the_standard_library() -> None:
    """`just bundle-local` runs it with `uv run --no-project`, and CI with the runner's python.
    It may use `engines.py`, beside it, to fetch CPython."""
    tree = ast.parse(Path(bundle_backend.__file__).read_text(encoding="utf-8"))
    imported = {
        alias.name
        for node in ast.walk(tree)
        if isinstance(node, ast.Import)
        for alias in node.names
    }
    imported |= {
        node.module for node in ast.walk(tree) if isinstance(node, ast.ImportFrom) and node.module
    }

    assert {name.split(".")[0] for name in imported} <= sys.stdlib_module_names | {"engines"}
