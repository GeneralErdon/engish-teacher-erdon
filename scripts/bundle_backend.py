"""Assemble the api the all-in-one desktop app ships: `just bundle-local`.

    uv run --no-project scripts/bundle_backend.py --dest apps/desktop/src-tauri/backend

1. `vt-api` is built for the target (`--target`, the host's by default) from the lock as it is,
   optimised. A Windows build links the C runtime statically: python-build-standalone shipped
   `vcruntime140.dll` beside `python.exe`, and a computer without the Visual C++ runtime must still
   start the api.
2. `dest` is emptied (v0.2's `python/` goes) and then holds the binary and its notices, nothing
   else: never `vt-fake-engine`, which the end-to-end tests build beside it.
3. What the api links is read from `cargo metadata`'s resolved graph for the target: the crates
   `vt-api` reaches through normal dependencies, proc macros included, the workspace's members
   left out (the repository's own MIT code). A GPL licence with no other choice stops the build.
4. `dest/THIRD-PARTY-NOTICES.txt` gathers every licence text: the engines' (unless
   `--no-engines`), SQLite's dedication (built into the api by libsqlite3-sys, whose crate holds
   none of SQLite's text), libyaml's notice, and each crate's own files; a crate with none gets
   the standard text of each licence it declares (`scripts/licences/spdx/`).

`--notices-only` writes the notices for `--target` without building: the Windows notices are
checked from Linux, and the api image's build stage writes its own with `--no-engines`.

Standard library only, on Python 3.13 or later (Debian trixie's `python3`).
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any

REPO = Path(__file__).resolve().parents[1]
LICENCES = Path(__file__).resolve().parent / "licences"
API = "vt-api"
_ENGINE_TITLES = {"llama": "llama.cpp and ggml", "whisper": "whisper.cpp and ggml"}
_LICENCE_NAMES = ("licen", "copying", "notice")
_SQLITE_TITLE = "SQLite (public domain), built into vt-api"
_LIBYAML_TITLE = "libyaml (MIT), translated to Rust in unsafe-libyaml"
_CRT_STATIC = ("-C", "target-feature=+crt-static")
_NOT_STATED = "licence not stated"
_LESSER = re.compile(
    r"GNU\s+(Library\s+or\s+)?Lesser\s+General\s+Public\s+License|\bLGPL[\w.+-]*",
    re.IGNORECASE,
)
_GPL = re.compile(r"\bA?GPL|General\s+Public\s+License", re.IGNORECASE)


class GplFound(Exception):  # noqa: N818 (the plan's name)
    """Linked crates under a GPL licence."""

    def __init__(self, offending: Sequence[tuple[str, str]]) -> None:
        names = ", ".join(f"{name} ({licence})" for name, licence in offending)
        super().__init__(f"GPL licensed crates cannot ship in the installer: {names}")
        self.offending = list(offending)


@dataclass(frozen=True)
class Crate:
    """A crate the api links: its licence expression (or where its terms are), its authors, and
    the texts of its licence files as `(label, text)`, the label being the file's path in the
    crate's folder."""

    name: str
    version: str
    licence: str
    authors: list[str]
    texts: list[tuple[str, str]]


# ---------------------------------------------------------------- cargo


def host_target() -> str:
    """The host's target triple: the `host:` line of `rustc -vV`."""
    shown = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True)  # noqa: S607
    for line in shown.stdout.splitlines():
        if line.startswith("host:"):
            return line.removeprefix("host:").strip()
    raise RuntimeError(f"rustc -vV named no host:\n{shown.stdout}")


def cargo_metadata(target: str) -> dict[str, Any]:
    """The repository's resolved graph, from the lock as it is, for `target`'s platform."""
    shown = subprocess.run(  # noqa: S603
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],  # noqa: S607
        capture_output=True,
        # Cargo writes UTF-8 whatever the locale (cp1252 on Windows): crate descriptions are not
        # all ASCII.
        encoding="utf-8",
        check=True,
        cwd=REPO,
    )
    metadata: dict[str, Any] = json.loads(shown.stdout)
    return metadata


def _executable(target: str) -> str:
    return f"{API}.exe" if "windows" in target else API


def build_api(target: str, target_dir: Path) -> Path:
    """Builds the api's binary alone for `target`, and returns where Cargo put it under
    `target_dir` (the metadata's `target_directory`, so a `CARGO_TARGET_DIR` elsewhere works). For
    a `*-windows-msvc` target the C runtime is linked statically, after the inherited flags; with
    `--target` they reach the api, not the build scripts."""
    env = dict(os.environ)
    if target.endswith("-windows-msvc"):
        if "CARGO_ENCODED_RUSTFLAGS" in env:  # it wins over RUSTFLAGS, so the flag goes there
            flags = [flag for flag in env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f") if flag]
            env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join([*flags, *_CRT_STATIC])
        else:
            env["RUSTFLAGS"] = " ".join([*env.get("RUSTFLAGS", "").split(), *_CRT_STATIC])
    subprocess.run(  # noqa: S603
        ["cargo", "build", "--release", "--locked", "-p", API, "--bin", API, "--target", target],  # noqa: S607
        check=True,
        cwd=REPO,
        env=env,
    )
    return target_dir / target / "release" / _executable(target)


# ---------------------------------------------------------------- the crates


def _normal(dependency: Mapping[str, Any]) -> bool:
    return any(kind.get("kind") is None for kind in dependency.get("dep_kinds", ()))


def crates(metadata: Mapping[str, Any], package: str = API) -> list[Crate]:
    """The crates `package` links: those it reaches through normal dependencies in the resolved
    graph (build-only and dev-only ones are left out, and so is what only they reach), without
    the workspace's members, whose own dependencies are followed all the same."""
    packages = {p["id"]: p for p in metadata["packages"]}
    members = set(metadata["workspace_members"])
    [root] = [i for i in members if packages[i]["name"] == package]
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    reached, waiting = {root}, [root]
    while waiting:
        for dependency in nodes[waiting.pop()]["deps"]:
            if _normal(dependency) and dependency["pkg"] not in reached:
                reached.add(dependency["pkg"])
                waiting.append(dependency["pkg"])
    linked = [packages[i] for i in reached - members]
    return [_crate(p) for p in sorted(linked, key=lambda p: (p["name"], p["version"]))]


def _crate(package: Mapping[str, Any]) -> Crate:
    licence_file = package.get("license_file")
    licence = package.get("license") or (f"see {licence_file}" if licence_file else _NOT_STATED)
    folder = Path(package["manifest_path"]).parent
    return Crate(
        name=package["name"],
        version=package["version"],
        licence=licence,
        authors=list(package.get("authors") or ()),
        texts=[(label, _text(folder / label)) for label in _licence_files(folder, licence_file)],
    )


def _licence_files(folder: Path, licence_file: str | None) -> list[str]:
    """The labels of a crate's licence texts: each file of its folder named like one (`windows`
    ships `license-mit`), each file of a REUSE `LICENSES/` folder, and its `license_file`, each
    file once."""
    labels: list[str] = []
    for entry in sorted(folder.iterdir(), key=lambda entry: entry.name):
        if entry.is_file() and entry.name.lower().startswith(_LICENCE_NAMES):
            labels.append(entry.name)
        elif entry.is_dir() and entry.name.lower() == "licenses":
            labels += sorted(
                file.relative_to(folder).as_posix() for file in entry.rglob("*") if file.is_file()
            )
    if licence_file:
        label = PurePosixPath(Path(licence_file).as_posix()).as_posix()
        known = {(folder / known).resolve() for known in labels}
        if (folder / label).resolve() not in known:
            labels.append(label)
    return labels


# ---------------------------------------------------------------- the GPL check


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


def _identifiers(licence: str) -> list[str]:
    """The SPDX identifiers (licences and exceptions) of an expression, each once; an old-style
    `MIT/Apache-2.0` is read as a choice."""
    tokens = _spdx_tokens(licence.replace("/", " OR "))
    seen = dict.fromkeys(token for token in tokens if token not in _SPDX_OPERATORS)
    return list(seen)


# ---------------------------------------------------------------- the notices


def _section(title: str, texts: Iterable[str]) -> str:
    return f"=== {title} ===\n\n" + "\n\n".join(texts) + "\n"


def _crate_section(crate: Crate) -> str:
    title = f"{crate.name} {crate.version} ({crate.licence})"
    if crate.texts:
        return _section(title, (text for _, text in crate.texts))
    identifiers = [] if crate.licence == _NOT_STATED else _identifiers(crate.licence)
    if not identifiers:
        raise FileNotFoundError(f"{crate.name} {crate.version}: no licence file and no licence")
    standard = []
    for identifier in identifiers:
        file = LICENCES / "spdx" / f"{identifier}.txt"
        if not file.is_file():
            raise FileNotFoundError(
                f"{crate.name} {crate.version} ships no licence file and {identifier} has no "
                f"standard text in {file.parent}: vendor it before the notices can be written"
            )
        standard.append(_text(file))
    authors = ", ".join(crate.authors) or f"the {crate.name} authors"
    return _section(title, [f"Copyright: {authors}", *standard])


def notices(crates: Sequence[Crate], engines_dir: Path | None) -> str:
    """The notices' text: the engines' licences (an engine folder without its LICENSE stops the
    build: the notice must ship with the engine), SQLite's dedication, libyaml's notice when it is
    vendored, then each crate."""
    parts = ["Third-party software in voice-tutor's api (vt-api) and what ships beside it.\n"]
    if engines_dir is not None:
        for engine, title in _ENGINE_TITLES.items():
            files = sorted((engines_dir / engine).glob("LICENSE*"))
            if not files:
                raise FileNotFoundError(
                    f"{engines_dir / engine}: no LICENSE file; {title}'s notice must ship with it"
                )
            parts += [_section(f"{title} ({file.name})", [_text(file)]) for file in files]
    parts.append(_section(_SQLITE_TITLE, [_text(LICENCES / "sqlite.txt")]))
    if (LICENCES / "libyaml.txt").is_file():
        parts.append(_section(_LIBYAML_TITLE, [_text(LICENCES / "libyaml.txt")]))
    parts += [_crate_section(crate) for crate in crates]
    return "\n".join(parts)


def write_notices(dest: Path, crates: Sequence[Crate], engines_dir: Path | None) -> None:
    """`dest/THIRD-PARTY-NOTICES.txt`, written only once every text is found."""
    text = notices(crates, engines_dir)
    (dest / "THIRD-PARTY-NOTICES.txt").write_text(text, encoding="utf-8")


# ---------------------------------------------------------------- the backend


def _empty(dest: Path) -> None:
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)


def assemble(dest: Path, binary: Path) -> None:
    """Empties `dest`, then copies the binary into it under its own name, with its mode."""
    _empty(dest)
    shutil.copy2(binary, dest / binary.name)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="bundle_backend.py", description=__doc__.splitlines()[0])
    parser.add_argument("--dest", type=Path, default=REPO / "apps/desktop/src-tauri/backend")
    parser.add_argument("--engines", type=Path, default=REPO / ".engines")
    parser.add_argument("--target", help="the target triple (default: the host's)")
    parser.add_argument(
        "--notices-only", action="store_true", help="write the notices for --target, no build"
    )
    parser.add_argument(
        "--no-engines", action="store_true", help="leave the engines' licences out (Docker)"
    )
    args = parser.parse_args(argv)
    target = args.target or host_target()
    metadata = cargo_metadata(target)
    linked = crates(metadata)
    check_no_gpl([(crate.name, crate.licence) for crate in linked])
    # Every text is found before the build, so a missing one fails at once.
    text = notices(linked, None if args.no_engines else args.engines)
    if args.notices_only:
        args.dest.mkdir(parents=True, exist_ok=True)  # beside whatever is there: nothing removed
    else:
        assemble(args.dest, build_api(target, Path(metadata["target_directory"])))
    (args.dest / "THIRD-PARTY-NOTICES.txt").write_text(text, encoding="utf-8")
    size = sum(f.stat().st_size for f in args.dest.rglob("*") if f.is_file())
    print(
        f"backend: {args.dest} for {target} ({size / 2**20:.1f} MiB, {len(linked)} crates, no GPL)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
