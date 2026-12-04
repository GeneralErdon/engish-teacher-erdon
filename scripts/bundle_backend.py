"""Assemble the api the all-in-one desktop app ships: `just bundle-local`.

    uv run --no-project scripts/bundle_backend.py --dest apps/desktop/src-tauri/backend

1. The pinned CPython (python-build-standalone `install_only`, `engines.toml`) goes to
   `dest/python/`.
   Its symbolic links go (Tauri's bundler would copy each as a whole file): `bin/python3` becomes
   the interpreter itself.
2. The api's locked requirements (with their hashes) and its two wheels (vt-contracts, vt-api)
   are installed straight into it with `uv pip install --no-deps`: no virtual environment,
   nothing fetched unlocked.
3. What a learner never runs goes: CPython's test suite, IDLE, Tk, ensurepip, packages' tests.
   Then everything is compiled to hash-checked bytecode (PEP 552): the installers copy files with
   new modification times, which would make time-checked bytecode stale on every start.
4. Every bundled package's licence is read; a GPL one with no other choice stops the build (the
   installer must not carry GPL code). `dest/THIRD-PARTY-NOTICES.txt` gathers every licence
   text: the engines', CPython's, and OpenSSL's and SQLCipher's (built into CPython and wheels
   that carry no text of theirs; vendored in `scripts/licences/`).

Standard library only (and `engines.py` beside it).
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from collections.abc import Sequence
from email.parser import HeaderParser
from pathlib import Path

import engines

REPO = Path(__file__).resolve().parents[1]
LICENCES = Path(__file__).resolve().parent / "licences"
_UNUSED_STDLIB = ("idlelib", "tkinter", "ensurepip", "test")
_LICENCE_FILES = ("LICENSE*", "LICENCE*", "COPYING*", "NOTICE*")
_ENGINE_TITLES = {"llama": "llama.cpp and ggml", "whisper": "whisper.cpp and ggml"}
# Built into what ships, with no licence text of theirs in the bundle (checked on the first real
# bundle): python-build-standalone builds OpenSSL into CPython; sqlcipher3's wheel builds SQLCipher
# and OpenSSL into its `_sqlite3`; cryptography's wheel builds OpenSSL in.
_VENDORED = (
    ("openssl.txt", "OpenSSL (Apache-2.0), built into CPython, sqlcipher3 and cryptography"),
    ("sqlcipher.txt", "SQLCipher (BSD-3-Clause), built into sqlcipher3"),
)
_LESSER = re.compile(
    r"GNU\s+(Library\s+or\s+)?Lesser\s+General\s+Public\s+License|\bLGPL[\w.+-]*",
    re.IGNORECASE,
)
_GPL = re.compile(r"\bA?GPL|General\s+Public\s+License", re.IGNORECASE)


class GplFound(Exception):  # noqa: N818 (the plan's name)
    """Bundled distributions under a GPL licence."""

    def __init__(self, offending: Sequence[tuple[str, str]]) -> None:
        names = ", ".join(f"{name} ({licence})" for name, licence in offending)
        super().__init__(f"GPL licensed packages cannot ship in the installer: {names}")
        self.offending = list(offending)


# ---------------------------------------------------------------- CPython and the packages


def _interpreter(python: Path) -> Path:
    return python / "python.exe" if sys.platform == "win32" else python / "bin" / "python3"


def _stdlib(python: Path) -> Path:
    if sys.platform == "win32":
        return python / "Lib"
    found = sorted(python.glob("lib/python3.*"))
    if not found:
        raise FileNotFoundError(f"{python}: no lib/python3.* in this CPython")
    return found[0]


def _uv() -> str:
    uv = os.environ.get("UV") or shutil.which("uv")
    if uv is None:
        raise FileNotFoundError("uv is not installed: https://docs.astral.sh/uv/")
    return uv


def assemble(
    *, dest: Path, python_archive: Path, wheels: Sequence[Path], requirements: Path
) -> None:
    """`dest/python/`: the pinned CPython with the api installed into it, trimmed."""
    dest.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix=".python-", dir=dest))
    try:
        with tarfile.open(python_archive) as archive:
            # "data" refuses absolute paths, `..`, links leading out and device files.
            archive.extractall(work, filter="data")
        python = work / "python"
        if not _interpreter(python).exists() and not _interpreter(python).is_symlink():
            raise FileNotFoundError(
                f"{python_archive.name}: not an install_only CPython (no python/"
                f"{_interpreter(python).relative_to(python).as_posix()})"
            )
        target = dest / "python"
        if target.exists():
            shutil.rmtree(target)  # nothing of an earlier build stays
        python.replace(target)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    _no_links(target)
    interpreter = _interpreter(target)
    subprocess.run(  # noqa: S603 (uv, with our own arguments)
        [
            _uv(),
            "pip",
            "install",
            "--python",
            str(interpreter),
            "--no-deps",
            "-r",
            str(requirements),
            *(str(wheel) for wheel in wheels),
        ],
        check=True,
    )
    stdlib = _stdlib(target)
    for name in _UNUSED_STDLIB:
        shutil.rmtree(stdlib / name, ignore_errors=True)
    site_packages = stdlib / "site-packages"
    for tests in sorted(site_packages.rglob("tests"), key=lambda p: len(p.parts)):
        if tests.is_dir():
            shutil.rmtree(tests, ignore_errors=True)
    _compile(interpreter, stdlib)


def _no_links(python: Path) -> None:
    """python-build-standalone ships `bin/python3 -> python3.14` and about a thousand other
    links. Tauri's bundler copies a link as a whole file (the AppImage held the interpreter three
    times), so the interpreter takes the name the app runs and every link goes."""
    launched = _interpreter(python)
    if launched.is_symlink():
        real = launched.resolve()
        launched.unlink()
        real.replace(launched)
    for link in [p for p in python.rglob("*") if p.is_symlink()]:
        link.unlink()


def _compile(interpreter: Path, stdlib: Path) -> None:
    """Bytecode for the standard library and site-packages (inside it), checked by a hash of the
    source, not its time (PEP 552): an installed app cannot write bytecode, and the installers
    give every file a new time. A file that does not compile (a package's template, say) is only
    imported slower: it does not stop the build."""
    argv = [
        str(interpreter), "-I", "-m", "compileall", "-q", "-j", "0",
        "--invalidation-mode", "checked-hash", str(stdlib),
    ]  # fmt: skip
    # the bundled interpreter, with our own arguments
    compiled = subprocess.run(argv, check=False)  # noqa: S603
    if compiled.returncode != 0:
        print(f"compileall: some files did not compile (exit {compiled.returncode})")


# ---------------------------------------------------------------- licences


def licence_report(site_packages: Path) -> list[tuple[str, str]]:
    """(distribution, licence) for each installed distribution: License-Expression, else
    License, else its `License ::` classifiers."""
    report = []
    for info in sorted(site_packages.glob("*.dist-info")):
        metadata = info / "METADATA"
        if not metadata.is_file():
            continue
        headers = HeaderParser().parsestr(metadata.read_text(encoding="utf-8", errors="replace"))
        name = headers.get("Name") or info.name.split("-", 1)[0]
        licence = (headers.get("License-Expression") or "").strip()
        if not licence:
            text = (headers.get("License") or "").strip()
            licence = "" if text.upper() == "UNKNOWN" else text
        if not licence:
            classifiers = headers.get_all("Classifier") or []
            licence = "; ".join(c for c in classifiers if c.startswith("License ::"))
        report.append((name, licence))
    return report


def check_no_gpl(report: Sequence[tuple[str, str]]) -> None:
    """Raises `GplFound` for a GPL or AGPL licence with no other choice. LGPL passes; so does an
    SPDX choice (`GPL-2.0-or-later OR MIT`) with a side out of the GPL, which the app takes. A
    list of classifiers does not say whether it is a choice: a GPL one in it is refused."""
    offending = [(name, licence) for name, licence in report if not _acceptable(licence)]
    if offending:
        raise GplFound(offending)


def _copyleft(licence: str) -> bool:
    return bool(_GPL.search(_LESSER.sub(" ", licence)))


_SPDX_TOKEN = re.compile(r"\s*(\(|\)|[A-Za-z0-9.+:-]+)")
_SPDX_OPERATORS = frozenset({"AND", "OR", "WITH", "(", ")"})


class _NotSpdx(Exception):  # noqa: N818 (a signal, not an error)
    pass


class _Spdx:
    """An SPDX licence expression, read for one question: is there a way out of the GPL? OR
    takes either side, AND needs both and binds tighter, WITH's exception changes nothing."""

    def __init__(self, tokens: list[str]) -> None:
        self.tokens = tokens
        self.at = 0

    def _take(self, token: str) -> bool:
        if self.at < len(self.tokens) and self.tokens[self.at] == token:
            self.at += 1
            return True
        return False

    def _identifier(self) -> str:
        if self.at >= len(self.tokens) or self.tokens[self.at] in _SPDX_OPERATORS:
            raise _NotSpdx
        self.at += 1
        return self.tokens[self.at - 1]

    def either(self) -> bool:
        acceptable = self._both()
        while self._take("OR"):
            other = self._both()
            acceptable = acceptable or other
        return acceptable

    def _both(self) -> bool:
        acceptable = self._one()
        while self._take("AND"):
            other = self._one()
            acceptable = acceptable and other
        return acceptable

    def _one(self) -> bool:
        if self._take("("):
            acceptable = self.either()
            if not self._take(")"):
                raise _NotSpdx
        else:
            acceptable = not _copyleft(self._identifier())
        if self._take("WITH"):
            self._identifier()
        return acceptable


def _spdx_tokens(licence: str) -> list[str]:
    text, tokens, at = licence.strip(), [], 0
    while at < len(text):
        match = _SPDX_TOKEN.match(text, at)
        if match is None:
            return []
        tokens.append(match.group(1))
        at = match.end()
    return tokens


def _acceptable(licence: str) -> bool:
    """An SPDX expression is read as one; anything else (free text, classifiers) is searched."""
    tokens = _spdx_tokens(licence)
    if tokens:
        expression = _Spdx(tokens)
        try:
            acceptable = expression.either()
        except _NotSpdx:
            pass
        else:
            if expression.at == len(tokens):
                return acceptable
    return not _copyleft(licence)


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace").strip()


def write_notices(dest: Path, report: Sequence[tuple[str, str]], engines_dir: Path) -> None:
    """`dest/THIRD-PARTY-NOTICES.txt`: every licence text of what the installer carries. An engine
    folder without its LICENSE stops the build: the notice must ship with the engine."""
    licences = dict(report)
    parts = ["Third-party software in voice-tutor's all-in-one desktop app.\n"]
    for engine, title in _ENGINE_TITLES.items():
        files = sorted((engines_dir / engine).glob("LICENSE*"))
        if not files:
            raise FileNotFoundError(
                f"{engines_dir / engine}: no LICENSE file; {title}'s notice must ship with it"
            )
        for file in files:
            parts.append(f"=== {title} ({file.name}) ===\n\n{_text(file)}\n")
    for file in sorted(dest.glob("python/**/LICENSE.txt"), key=lambda p: len(p.parts))[:1]:
        parts.append(f"=== CPython (PSF) ===\n\n{_text(file)}\n")
    for name, title in _VENDORED:
        parts.append(f"=== {title} ===\n\n{_text(LICENCES / name)}\n")
    for info in sorted(dest.rglob("*.dist-info")):
        texts = [f for pattern in _LICENCE_FILES for f in sorted(info.glob(pattern)) if f.is_file()]
        texts += sorted(f for f in (info / "licenses").rglob("*") if f.is_file())
        headers = HeaderParser().parsestr(
            _text(info / "METADATA") if (info / "METADATA").is_file() else ""
        )
        name = headers.get("Name") or info.name.split("-", 1)[0]
        body = "\n\n".join(_text(f) for f in texts) or "(no licence file in the distribution)"
        parts.append(f"=== {name} ({licences.get(name) or 'licence not stated'}) ===\n\n{body}\n")
    (dest / "THIRD-PARTY-NOTICES.txt").write_text("\n".join(parts), encoding="utf-8")


# ---------------------------------------------------------------- the command


def _run(*argv: str) -> None:
    subprocess.run([_uv(), *argv], check=True, cwd=REPO)  # noqa: S603


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="bundle_backend.py", description=__doc__.splitlines()[0])
    parser.add_argument("--dest", type=Path, default=REPO / "apps/desktop/src-tauri/backend")
    parser.add_argument("--engines", type=Path, default=REPO / ".engines")
    args = parser.parse_args(argv)
    platform = engines.current_platform()
    manifest = engines.load_manifest(REPO / "engines.toml")
    engines.fetch(manifest, args.engines, platform, only=("python",))
    pin = manifest["python"][platform]
    archive = args.engines / ".cache" / f"{str(pin['sha256']).lower()}.tar.gz"
    with tempfile.TemporaryDirectory(prefix="vt-bundle-") as scratch:
        work = Path(scratch)
        requirements = work / "requirements.txt"
        _run(
            "export", "--package", "vt-api", "--no-dev", "--no-emit-workspace", "--frozen",
            "--output-file", str(requirements),
        )  # fmt: skip
        _run("build", "--package", "vt-contracts", "--wheel", "--out-dir", str(work))
        _run("build", "--package", "vt-api", "--wheel", "--out-dir", str(work))
        assemble(
            dest=args.dest,
            python_archive=archive,
            wheels=sorted(work.glob("*.whl")),
            requirements=requirements,
        )
    report = licence_report(_stdlib(args.dest / "python") / "site-packages")
    check_no_gpl(report)
    write_notices(args.dest, report, args.engines)
    size = sum(f.stat().st_size for f in args.dest.rglob("*") if f.is_file())
    print(f"backend: {args.dest} ({size // (1024 * 1024)} MiB, {len(report)} packages, no GPL)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
