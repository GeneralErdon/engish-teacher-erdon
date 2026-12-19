"""`scripts/bundle_backend.py`: builds the Rust api and assembles the all-in-one app's `backend/`
(`just bundle-local`), with the third-party notices of what it links.

All offline, and nothing real runs:
- `subprocess.run` is replaced (`Commands`). It answers `rustc -vV` with a host line, `cargo
  metadata` with the hand-made graph of `fixtures/cargo_metadata.json`, and `cargo build` by
  laying out `vt-api` (and a stale `vt-fake-engine`) in the graph's `target_directory`, as Cargo
  would. Any other command fails the test, and `subprocess.Popen` is refused, so a real `cargo
  build` can never start.
- `fixtures/cargo_metadata.json` is a cut-down `cargo metadata --format-version 1`: only the fields
  the script reads. Its `manifest_path`s are relative to `fixtures/`, where each crate's folder
  holds the files its case needs; the tests make them absolute, as Cargo writes them. Texts that
  must never reach the notices say so: `NOT LINKED`, `NOT A THIRD PARTY`, `NOT A LICENCE`, `NOT IN
  THE CRATE'S FOLDER`, `NOT PICKED`.
- The vendored texts (SQLite's dedication, the standard SPDX texts, libyaml's notice) are read
  from `bundle_backend.LICENCES` when `write_notices` runs: `LICENCES / "sqlite.txt"`, `LICENCES /
  "spdx" / f"{identifier}.txt"` and, when it is there, `LICENCES / "libyaml.txt"`. The tests point
  it at a folder of their own (`licences`); only
  `test_the_repository_vendors_the_texts_the_notices_need` reads the real `scripts/licences/`.
- A crate's `texts` are `(label, text)` pairs, the label being the file's name or its path in the
  crate's folder.

Plan: milestone 5, Task 3 ("The bundle of the Rust api, its notices, and the installers' checks")
and Review Focus 7 (a Windows computer without the Visual C++ runtime).
"""

import ast
import json
import locale
import os
import re
import shutil
import stat
import subprocess
import sys
import urllib.request
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path, PurePath
from typing import Any, NoReturn

import bundle_backend
import pytest

REPO = Path(__file__).resolve().parents[2]
FIXTURES = Path(__file__).resolve().parent / "fixtures"
WINDOWS = sys.platform == "win32"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"

LINUX = "x86_64-unknown-linux-gnu"
WINDOWS_TARGET = "x86_64-pc-windows-msvc"
CRT_STATIC = ["-C", "target-feature=+crt-static"]

API = b"\x7fELF vt-api, as the fake cargo builds it"
FAKE_ENGINE = b"\x7fELF vt-fake-engine: the end-to-end tests' stand-in, never shipped"

LLAMA_LICENCE = "MIT License, Copyright (c) the llama.cpp and ggml authors"
WHISPER_LICENCE = "MIT License, Copyright (c) the whisper.cpp and ggml authors"
SQLITE_TITLE = "SQLite (public domain), built into vt-api"
SQLITE = "SQLITE DEDICATION (the tests' copy): The author disclaims copyright to this source code."
LIBYAML = "LIBYAML NOTICE (the tests' copy): Copyright (c) 2006-2016 Kirill Simonov"
STANDARD = {
    "MIT": "STANDARD MIT (the tests' copy): Permission is hereby granted, free of charge",
    "Apache-2.0": "STANDARD Apache-2.0 (the tests' copy): Apache License, Version 2.0",
    "Unicode-3.0": "STANDARD Unicode-3.0 (the tests' copy): UNICODE LICENSE V3",
}
NEVER_IN_THE_NOTICES = (
    "NOT LINKED",
    "NOT A THIRD PARTY",
    "NOT A LICENCE",
    "NOT IN THE CRATE'S FOLDER",
    "NOT PICKED",
)

# What `crates()` finds in the fixture for vt-api: (name, version) -> the files of its folder that
# are its texts.
LINKED: dict[tuple[str, str], tuple[str, ...]] = {
    ("serde", "1.0.228"): ("LICENSE-MIT", "LICENSE-APACHE"),
    # a proc macro: it runs in the compiler, and its expansion is in the binary
    ("serde_derive", "1.0.228"): ("LICENSE-MIT", "LICENSE-APACHE"),
    # not its third_party/fiat/LICENSE: the crate's folder only
    ("ring", "0.17.14"): ("LICENSE", "LICENSE-BoringSSL", "LICENSE-other-bits"),
    # in the repository but excluded from the workspace: third-party code
    ("unsafe-libyaml", "0.2.11"): ("LICENSE-MIT",),
    ("mime_guess", "2.0.5"): ("LICENSE",),
    # reached both as a normal and as a build dependency of mime_guess
    ("unicase", "2.8.1"): ("LICENSE-MIT", "LICENSE-APACHE"),
    # a cfg(windows) dependency: `--filter-platform` already chose the target's
    ("windows-link", "0.2.1"): ("license-mit", "license-apache-2.0"),
    # normal from vt-api, and a build dependency of ring
    ("memchr", "2.7.6"): ("COPYING", "LICENSE-MIT"),
    ("notice-holder", "1.0.0"): ("LICENSE-APACHE", "NOTICE"),
    ("reuse-lib", "0.3.0"): ("LICENSES/MIT.txt", "LICENSES/Apache-2.0.txt"),
    ("terms-crate", "1.1.0"): ("legal/TERMS.txt",),
    ("dup-terms", "1.0.0"): ("LICENSE.md",),
    ("bare-crate", "0.1.0"): (),
    # two versions of one crate, both linked
    ("bitflags", "1.3.2"): ("LICENSE-MIT", "LICENSE-APACHE"),
    ("bitflags", "2.10.0"): ("LICENSE-MIT", "LICENSE-APACHE"),
}


# ---------------------------------------------------------------- the graph


def _metadata(target_directory: Path) -> dict[str, Any]:
    """The fixture graph, with absolute paths as Cargo writes them."""
    metadata: dict[str, Any] = json.loads(
        (FIXTURES / "cargo_metadata.json").read_text(encoding="utf-8")
    )
    for package in metadata["packages"]:
        package["manifest_path"] = str(FIXTURES / package["manifest_path"])
    metadata["workspace_root"] = str(FIXTURES / metadata["workspace_root"])
    metadata["target_directory"] = str(target_directory)
    return metadata


def _folder(metadata: Mapping[str, Any], name: str, version: str) -> Path:
    [package] = [p for p in metadata["packages"] if p["name"] == name and p["version"] == version]
    return Path(package["manifest_path"]).parent


def _add_crate(
    metadata: dict[str, Any],
    folder: Path,
    name: str,
    version: str,
    licence: str | None,
    *,
    parent: str = "vt-api",
    kind: str | None = None,
) -> None:
    """A registry crate in `folder`, a dependency of `parent` (`kind` null: a normal one)."""
    package_id = f"{REGISTRY}#{name}@{version}"
    crate = name.replace("-", "_")
    metadata["packages"].append(
        {
            "name": name,
            "version": version,
            "id": package_id,
            "license": licence,
            "license_file": None,
            "authors": [],
            "source": REGISTRY,
            "manifest_path": str(folder / "Cargo.toml"),
            "targets": [
                {
                    "kind": ["lib"],
                    "crate_types": ["lib"],
                    "name": crate,
                    "src_path": str(folder / "src" / "lib.rs"),
                }
            ],
        }
    )
    metadata["resolve"]["nodes"].append(
        {"id": package_id, "dependencies": [], "deps": [], "features": []}
    )
    [parent_id] = [p["id"] for p in metadata["packages"] if p["name"] == parent]
    [node] = [n for n in metadata["resolve"]["nodes"] if n["id"] == parent_id]
    node["dependencies"].append(package_id)
    node["deps"].append(
        {"name": crate, "pkg": package_id, "dep_kinds": [{"kind": kind, "target": None}]}
    )


def _crate(
    crates: Sequence[bundle_backend.Crate], name: str, version: str | None = None
) -> bundle_backend.Crate:
    [crate] = [c for c in crates if c.name == name and version in (None, c.version)]
    return crate


def _assert_texts(crate: bundle_backend.Crate, folder: Path, relatives: Sequence[str]) -> None:
    """The crate's texts are exactly these files of its folder, each once, under its name."""
    found = sorted((PurePath(label).name, text.strip()) for label, text in crate.texts)
    expected = sorted(
        (PurePath(relative).name, (folder / relative).read_text(encoding="utf-8").strip())
        for relative in relatives
    )
    assert found == expected, crate.name


# ---------------------------------------------------------------- the fake commands


RUSTC_VV = """\
rustc 1.99.1 (4d2b1c3a9 2026-11-20)
binary: rustc
commit-hash: 4d2b1c3a9f0e8d7c6b5a49382716051f4e3d2c1b
commit-date: 2026-11-20
host: {host}
release: 1.99.1
LLVM version: 21.1.5
"""


@dataclass
class Run:
    """One command the script ran: its arguments, its folder and its environment."""

    argv: list[str]
    cwd: Path | None
    env: dict[str, str]

    @property
    def program(self) -> str:
        """`cargo` for `cargo`, `/usr/bin/cargo` or `cargo.exe`."""
        return PurePath(self.argv[0]).stem


class Commands:
    """`subprocess.run`, replaced: `rustc -vV`, `cargo metadata` and `cargo build`, as the real
    ones answer. `cargo build` lays out what it builds under `metadata["target_directory"]`, in a
    folder named after `--target` (without it, in `release/`, as Cargo does), beside a
    `vt-fake-engine` that an earlier `cargo test` left there."""

    def __init__(self, metadata: dict[str, Any]) -> None:
        self.metadata = metadata
        self.host = LINUX
        self.build_status = 0
        self.runs: list[Run] = []

    @property
    def target_directory(self) -> Path:
        return Path(self.metadata["target_directory"])

    def builds(self) -> list[Run]:
        return [run for run in self.runs if run.program == "cargo" and run.argv[1:2] == ["build"]]

    def __call__(self, args: Any, *_: Any, **kwargs: Any) -> subprocess.CompletedProcess[Any]:
        if isinstance(args, str | bytes) or kwargs.get("shell"):
            raise AssertionError(f"a command line as a list, not a shell string: {args!r}")
        argv = [os.fsdecode(argument) for argument in args]
        cwd, env = kwargs.get("cwd"), kwargs.get("env")
        run = Run(
            argv, None if cwd is None else Path(cwd), dict(os.environ if env is None else env)
        )
        self.runs.append(run)
        match run.program, argv[1:2]:
            case "rustc", ["-vV"]:
                output, status = RUSTC_VV.format(host=self.host), 0
            case "cargo", ["metadata"]:
                output, status = json.dumps(self.metadata), 0
            case "cargo", ["build"]:
                output, status = "", self._build(argv)
            case _:
                raise AssertionError(f"an unexpected command: {argv}")
        captured = kwargs.get("capture_output") or kwargs.get("stdout") == subprocess.PIPE
        text = any(kwargs.get(key) for key in ("text", "universal_newlines", "encoding", "errors"))
        stdout = (output if text else output.encode()) if captured else None
        stderr = ("" if text else b"") if captured else None
        if kwargs.get("check") and status:
            raise subprocess.CalledProcessError(status, args, stdout, stderr)
        return subprocess.CompletedProcess(args, status, stdout, stderr)

    def _build(self, argv: list[str]) -> int:
        if self.build_status:
            return self.build_status
        target = _option(argv, "--target") if "--target" in argv else None
        release = self.target_directory / (target or "") / "release"
        exe = ".exe" if target is not None and "windows" in target else ""
        (release / "deps").mkdir(parents=True, exist_ok=True)
        (release / "deps" / f"vt_api-0a1b2c3d{exe}").write_bytes(API)
        (release / "vt-api.d").write_text("vt-api: src/main.rs\n", encoding="utf-8")
        for name, content in ((f"vt-api{exe}", API), (f"vt-fake-engine{exe}", FAKE_ENGINE)):
            (release / name).write_bytes(content)
            (release / name).chmod(0o755)
        return 0


def _refuse_popen(*args: Any, **kwargs: Any) -> NoReturn:
    raise AssertionError(f"subprocess.run only: a real process was about to start ({args!r})")


def _refuse_network(*args: Any, **kwargs: Any) -> NoReturn:
    raise AssertionError(f"the bundle downloads nothing ({args!r})")


@pytest.fixture
def commands(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Commands:
    fake = Commands(_metadata(tmp_path / "cargo-target"))
    monkeypatch.setattr(subprocess, "run", fake)
    monkeypatch.setattr(subprocess, "Popen", _refuse_popen)
    monkeypatch.setattr(urllib.request, "urlopen", _refuse_network)
    return fake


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


# ---------------------------------------------------------------- the texts and the engines


@pytest.fixture
def licences(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """`scripts/licences/` as the tests' own: SQLite's text and three standard SPDX texts."""
    folder = tmp_path / "licences"
    (folder / "spdx").mkdir(parents=True)
    (folder / "sqlite.txt").write_text(f"{SQLITE}\n", encoding="utf-8")
    for identifier, text in STANDARD.items():
        (folder / "spdx" / f"{identifier}.txt").write_text(f"{text}\n", encoding="utf-8")
    monkeypatch.setattr(bundle_backend, "LICENCES", folder)
    return folder


def _engines(tmp_path: Path) -> Path:
    """`.engines/` as `just engines` lays it out: each engine's folder with its LICENSE, and the
    download cache, which holds no licence."""
    engines_dir = tmp_path / "engines"
    for engine, text in (("llama", LLAMA_LICENCE), ("whisper", WHISPER_LICENCE)):
        (engines_dir / engine).mkdir(parents=True)
        (engines_dir / engine / "LICENSE").write_text(text, encoding="utf-8")
        (engines_dir / engine / f"{engine}-server").write_bytes(b"BINARY: not a licence")
    (engines_dir / ".cache").mkdir()
    (engines_dir / ".cache" / "llama.laid-out").write_text("0" * 64, encoding="utf-8")
    return engines_dir


def _new_crate(
    name: str,
    version: str,
    licence: str,
    texts: Sequence[tuple[str, str]] = (),
    authors: Sequence[str] = (),
) -> bundle_backend.Crate:
    return bundle_backend.Crate(
        name=name, version=version, licence=licence, authors=list(authors), texts=list(texts)
    )


def _ring() -> bundle_backend.Crate:
    return _new_crate(
        "ring",
        "0.17.14",
        "Apache-2.0 AND ISC",
        [("LICENSE", "TEXT ring LICENSE"), ("LICENSE-BoringSSL", "TEXT ring LICENSE-BoringSSL")],
    )


def _serde() -> bundle_backend.Crate:
    return _new_crate(
        "serde",
        "1.0.228",
        "MIT OR Apache-2.0",
        [
            ("LICENSE-MIT", "TEXT serde LICENSE-MIT"),
            ("LICENSE-APACHE", "TEXT serde LICENSE-APACHE"),
        ],
        ["David Tolnay <dtolnay@gmail.com>"],
    )


def _notices(dest: Path) -> str:
    return (dest / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")


def _headers(notices: str) -> list[str]:
    return [line for line in notices.splitlines() if line.startswith("===")]


def _section(notices: str, header: str) -> str:
    """From `header` to the next `===` line."""
    start = notices.index(header) + len(header)
    end = notices.find("\n===", start)
    return notices[start : None if end == -1 else end]


# ---------------------------------------------------------------- building


def test_host_target_is_rustcs_host_line(commands: Commands) -> None:
    commands.host = "aarch64-unknown-linux-gnu"

    assert bundle_backend.host_target() == "aarch64-unknown-linux-gnu"

    [run] = commands.runs
    assert run.program == "rustc"
    assert run.argv[1:] == ["-vV"]


def test_cargo_metadata_reads_the_locked_graph_for_the_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, commands: Commands
) -> None:
    monkeypatch.chdir(tmp_path)  # run from anywhere, it reads the repository's workspace

    assert bundle_backend.cargo_metadata(WINDOWS_TARGET) == commands.metadata

    [run] = commands.runs
    assert run.program == "cargo"
    assert run.argv[1:] == [
        "metadata", "--format-version", "1", "--locked", "--filter-platform", WINDOWS_TARGET,
    ]  # fmt: skip
    assert run.cwd is not None
    assert run.cwd.resolve() == REPO


# U+2019 (its UTF-8 decodes in cp1252, wrongly) and U+00C1 (its UTF-8 holds 0x81: not cp1252).
DESCRIPTION = "Tauri\u2019s shell, by \u00c1ngel P\u00e9rez"


def test_cargo_metadata_is_read_as_utf8_whatever_the_locale(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Windows CI: the locale's encoding is cp1252, and since the Tauri crate joined the workspace
    the metadata holds UTF-8 that cp1252 cannot read (0x81, in `Á`'s bytes, is undefined there;
    U+2019 would only turn into mojibake). Cargo writes UTF-8: it must be read as such.

    The real `subprocess.run` reads the output here; only the program is a stand-in, a Python
    script printing the metadata as UTF-8 bytes (it runs the same way on every platform).
    """
    metadata = {
        "packages": [
            {"name": "voice-tutor-desktop", "description": DESCRIPTION},
        ],
        "target_directory": str(tmp_path / "target"),
    }
    printed = tmp_path / "metadata.json"
    printed.write_bytes(json.dumps(metadata, ensure_ascii=False).encode("utf-8"))
    fake_cargo = tmp_path / "fake_cargo.py"
    fake_cargo.write_text(
        "import sys\n"
        "from pathlib import Path\n"
        f"sys.stdout.buffer.write(Path({str(printed)!r}).read_bytes())\n",
        encoding="utf-8",
    )
    real_run = subprocess.run
    asked: list[list[str]] = []

    def run(args: Sequence[str], **kwargs: Any) -> subprocess.CompletedProcess[Any]:
        asked.append(list(args))
        assert args[0] == "cargo", args
        return real_run([sys.executable, str(fake_cargo), *args[1:]], **kwargs)

    monkeypatch.setattr(subprocess, "run", run)
    monkeypatch.setattr(locale, "getencoding", lambda: "cp1252")
    monkeypatch.setattr(locale, "getpreferredencoding", lambda do_setlocale=True: "cp1252")

    shown = bundle_backend.cargo_metadata(WINDOWS_TARGET)

    assert shown == metadata
    assert shown["packages"][0]["description"] == DESCRIPTION
    assert [argv[:2] for argv in asked] == [["cargo", "metadata"]]


@pytest.mark.parametrize("target", [LINUX, WINDOWS_TARGET])
def test_build_api_builds_only_the_api_binary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, commands: Commands, target: str
) -> None:
    """The api's binary alone, from the lock as it is, optimised, for the target: never
    `vt-fake-engine`, never the workspace."""
    monkeypatch.chdir(tmp_path)

    bundle_backend.build_api(target=target, target_dir=commands.target_directory)

    [build] = commands.runs
    assert build.program == "cargo"
    assert build.argv[1:] == [
        "build", "--release", "--locked", "-p", "vt-api", "--bin", "vt-api", "--target", target,
    ]  # fmt: skip
    assert build.cwd is not None
    assert build.cwd.resolve() == REPO


@pytest.mark.parametrize(
    ("target", "name"),
    [
        pytest.param(LINUX, "vt-api", id="linux"),
        pytest.param(WINDOWS_TARGET, "vt-api.exe", id="windows"),
    ],
)
def test_the_binary_comes_from_cargos_target_directory(
    tmp_path: Path, commands: Commands, target: str, name: str
) -> None:
    """Global Constraints: a built binary is found under the metadata's `target_directory`, not
    `target/`, so a `CARGO_TARGET_DIR` elsewhere works."""
    target_dir = tmp_path / "elsewhere" / "cargo-target"
    commands.metadata["target_directory"] = str(target_dir)

    binary = bundle_backend.build_api(target=target, target_dir=target_dir)

    assert Path(binary).resolve() == (target_dir / target / "release" / name).resolve()
    assert Path(binary).read_bytes() == API


@pytest.mark.parametrize(
    "inherited",
    [pytest.param(None, id="no-rustflags"), pytest.param("-D warnings", id="inherited-rustflags")],
)
def test_windows_builds_link_the_c_runtime_statically(
    monkeypatch: pytest.MonkeyPatch, commands: Commands, inherited: str | None
) -> None:
    """Review Focus 7: a Windows computer without the Visual C++ runtime. python-build-standalone
    shipped `vcruntime140.dll` beside `python.exe`; `vt-api.exe` carries its C runtime instead.
    The flag goes in `RUSTFLAGS`, after what the developer or CI set there, and only for the
    Windows target: with `--target`, it reaches the api, not the build scripts."""
    monkeypatch.delenv("CARGO_ENCODED_RUSTFLAGS", raising=False)  # it would override RUSTFLAGS
    if inherited is None:
        monkeypatch.delenv("RUSTFLAGS", raising=False)
    else:
        monkeypatch.setenv("RUSTFLAGS", inherited)
    kept = (inherited or "").split()

    bundle_backend.build_api(target=WINDOWS_TARGET, target_dir=commands.target_directory)
    bundle_backend.build_api(target=LINUX, target_dir=commands.target_directory)

    windows, linux = commands.builds()
    assert windows.env.get("RUSTFLAGS", "").split() == [*kept, *CRT_STATIC]
    assert linux.env.get("RUSTFLAGS", "").split() == kept


def test_a_failing_build_stops_the_bundle(
    tmp_path: Path, commands: Commands, licences: Path
) -> None:
    commands.build_status = 101
    dest = tmp_path / "backend"

    with pytest.raises((subprocess.CalledProcessError, SystemExit)) as stopped:
        bundle_backend.main(["--dest", str(dest), "--engines", str(_engines(tmp_path))])

    if isinstance(stopped.value, SystemExit):
        assert stopped.value.code not in (0, None)
    assert commands.builds()  # it did run, and its failure stopped the bundle
    assert not (dest / "vt-api").exists()


# ---------------------------------------------------------------- the backend


@pytest.mark.parametrize(
    ("target", "name"),
    [
        pytest.param(LINUX, "vt-api", id="linux"),
        pytest.param(WINDOWS_TARGET, "vt-api.exe", id="windows"),
    ],
)
def test_the_backend_holds_only_the_api_and_its_notices(
    tmp_path: Path, licences: Path, target: str, name: str
) -> None:
    """What Tauri bundles is `backend/` whole: no `vt-fake-engine` from the target folder, and
    nothing of an earlier build, v0.2's 276 MiB `python/` above all."""
    exe = ".exe" if name.endswith(".exe") else ""
    release = tmp_path / "cargo-target" / target / "release"
    (release / "deps").mkdir(parents=True)
    (release / "deps" / f"vt_api-0a1b2c3d{exe}").write_bytes(API)
    (release / "vt-api.d").write_text("vt-api: src/main.rs\n", encoding="utf-8")
    (release / name).write_bytes(API)
    (release / f"vt-fake-engine{exe}").write_bytes(FAKE_ENGINE)
    dest = tmp_path / "src-tauri" / "backend"
    (dest / "python" / "bin").mkdir(parents=True)
    (dest / "python" / "bin" / "python3").write_bytes(b"v0.2's CPython")
    (dest / "THIRD-PARTY-NOTICES.txt").write_text("v0.2's notices", encoding="utf-8")
    (dest / "vt-fake-engine").write_bytes(FAKE_ENGINE)

    bundle_backend.assemble(dest=dest, binary=release / name)
    bundle_backend.write_notices(dest=dest, crates=[_serde()], engines_dir=_engines(tmp_path))

    assert sorted(p.name for p in dest.iterdir()) == sorted(["THIRD-PARTY-NOTICES.txt", name])
    assert (dest / name).read_bytes() == API
    assert "v0.2's notices" not in _notices(dest)


@pytest.mark.skipif(WINDOWS, reason="the exec bit is POSIX")
def test_assemble_keeps_the_exec_bit(tmp_path: Path) -> None:
    """The desktop app starts `backend/vt-api`: the .deb, the .rpm and the AppImage keep the mode
    Tauri finds."""
    binary = tmp_path / "release" / "vt-api"
    binary.parent.mkdir()
    binary.write_bytes(API)
    binary.chmod(0o750)
    dest = tmp_path / "backend"

    bundle_backend.assemble(dest=dest, binary=binary)

    assert os.access(dest / "vt-api", os.X_OK)
    assert stat.S_IMODE((dest / "vt-api").stat().st_mode) == 0o750


# ---------------------------------------------------------------- the crates


def test_crates_are_the_apis_normal_dependencies(tmp_path: Path) -> None:
    """Only what vt-api links, followed through the resolved graph's normal edges: not a
    dev-dependency (the fixture's GPL test helper) nor what only it reaches, not a build-only
    dependency (cc) nor what only it reaches (shlex), not what another member alone uses (clap),
    and not the workspace's members, the repository's own MIT code. Their dependencies are
    followed: unsafe-libyaml comes through vt-libyaml-events."""
    metadata = _metadata(tmp_path / "cargo-target")

    crates = bundle_backend.crates(metadata)

    found = [(crate.name, crate.version) for crate in crates]
    assert sorted(found) == sorted(LINKED)  # each once
    serde = _crate(crates, "serde")
    assert serde.licence == "MIT OR Apache-2.0"
    assert serde.authors == [
        "Erick Tryzelaar <erick.tryzelaar@gmail.com>",
        "David Tolnay <dtolnay@gmail.com>",
    ]
    for (name, version), relatives in LINKED.items():
        _assert_texts(_crate(crates, name, version), _folder(metadata, name, version), relatives)
    # another package of the workspace is its own root
    contracts = bundle_backend.crates(metadata, package="vt-contracts")
    assert sorted(crate.name for crate in contracts) == ["serde", "serde_derive"]


def test_licence_files_are_found_whatever_their_case(tmp_path: Path) -> None:
    """`windows` ships `license-mit`; ring its `LICENSE-BoringSSL`; memchr a `COPYING`; Apache's
    section 4d asks for a `NOTICE` to ship. Only the crate's own folder is read: not ring's
    `third_party/fiat/LICENSE`, nor a README or memchr's `UNLICENSE`."""
    metadata = _metadata(tmp_path / "cargo-target")

    crates = bundle_backend.crates(metadata)

    for name, version, relatives in (
        ("windows-link", "0.2.1", ("license-mit", "license-apache-2.0")),
        ("ring", "0.17.14", ("LICENSE", "LICENSE-BoringSSL", "LICENSE-other-bits")),
        ("memchr", "2.7.6", ("COPYING", "LICENSE-MIT")),
        ("notice-holder", "1.0.0", ("LICENSE-APACHE", "NOTICE")),
    ):
        _assert_texts(_crate(crates, name, version), _folder(metadata, name, version), relatives)


def test_a_reuse_licenses_folder_is_read_file_by_file(tmp_path: Path) -> None:
    """REUSE keeps one text per licence in `LICENSES/`: each is a text of its own, and the folder
    (whose name starts with "licen" too) is never read as a file."""
    metadata = _metadata(tmp_path / "cargo-target")

    crate = _crate(bundle_backend.crates(metadata), "reuse-lib")

    _assert_texts(
        crate,
        _folder(metadata, "reuse-lib", "0.3.0"),
        ("LICENSES/MIT.txt", "LICENSES/Apache-2.0.txt"),
    )


def test_a_license_file_field_is_read(tmp_path: Path) -> None:
    """`license-file` names a crate's own terms: the text is read, the licence says where it is,
    and a file the folder's rule also finds is read once."""
    metadata = _metadata(tmp_path / "cargo-target")

    crates = bundle_backend.crates(metadata)

    terms = _crate(crates, "terms-crate")
    assert terms.licence == "see legal/TERMS.txt"
    _assert_texts(terms, _folder(metadata, "terms-crate", "1.1.0"), ("legal/TERMS.txt",))
    duplicate = _crate(crates, "dup-terms")
    assert duplicate.licence == "see LICENSE.md"
    _assert_texts(duplicate, _folder(metadata, "dup-terms", "1.0.0"), ("LICENSE.md",))


def test_a_licence_that_is_not_utf8_is_read(tmp_path: Path) -> None:
    """Some crates ship a Latin-1 LICENSE: the bundle must not stop on it."""
    metadata = _metadata(tmp_path / "cargo-target")
    folder = tmp_path / "registry" / "latin-1.0.0"
    folder.mkdir(parents=True)
    (folder / "LICENSE").write_bytes(b"MIT License, Copyright (c) 2020 J\xf6rg M\xfcller")
    _add_crate(metadata, folder, "latin", "1.0.0", "MIT")

    crate = _crate(bundle_backend.crates(metadata), "latin")

    [(_, text)] = crate.texts
    assert "MIT License, Copyright (c) 2020 J" in text


def test_a_crate_without_licence_files_gets_the_standard_spdx_text(
    tmp_path: Path, licences: Path
) -> None:
    """rusqlite_migration ships no licence file: its notice is the standard text of its licence,
    under its authors. The fixture's bare-crate is shaped like it; the other expressions are read
    for each identifier in them."""
    metadata = _metadata(tmp_path / "cargo-target")
    bare = _crate(bundle_backend.crates(metadata), "bare-crate")
    assert bare.texts == []
    assert bare.authors == ["Jane Doe <jane@example.com>", "John Roe"]

    for expression, identifiers in (
        ("Apache-2.0", ["Apache-2.0"]),
        ("MIT OR Apache-2.0", ["MIT", "Apache-2.0"]),
        ("(MIT OR Apache-2.0) AND Unicode-3.0", ["MIT", "Apache-2.0", "Unicode-3.0"]),
    ):
        crate = _new_crate(bare.name, bare.version, expression, bare.texts, bare.authors)
        dest = tmp_path / f"backend-{len(identifiers)}"
        dest.mkdir()

        bundle_backend.write_notices(dest=dest, crates=[crate], engines_dir=None)

        section = _section(_notices(dest), f"=== bare-crate 0.1.0 ({expression}) ===")
        [copyright_line] = [line for line in section.splitlines() if line.startswith("Copyright:")]
        assert "Jane Doe <jane@example.com>" in copyright_line
        assert "John Roe" in copyright_line
        for identifier in identifiers:
            assert STANDARD[identifier] in section, (expression, identifier)
            assert section.index(copyright_line) < section.index(STANDARD[identifier])
        for identifier in STANDARD.keys() - set(identifiers):
            assert STANDARD[identifier] not in section, (expression, identifier)


def test_a_missing_standard_text_stops_the_bundle(tmp_path: Path, licences: Path) -> None:
    """A crate with no licence file of its own and a licence with no standard text vendored: the
    notice cannot be written, so nothing is."""
    dest = tmp_path / "backend"
    dest.mkdir()
    crate = _new_crate("odd-crate", "0.1.0", "MIT AND Odd-Licence-1.0", authors=["Odd Authors"])

    with pytest.raises(Exception, match=re.escape("Odd-Licence-1.0")) as stopped:
        bundle_backend.write_notices(dest=dest, crates=[_serde(), crate], engines_dir=None)

    assert "odd-crate" in str(stopped.value)
    assert not (dest / "THIRD-PARTY-NOTICES.txt").exists()


def test_a_gpl_crate_stops_the_bundle(
    tmp_path: Path, commands: Commands, licences: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """`check_no_gpl` reads each linked crate's licence, however deep: the installer must not
    carry GPL code. The fixture's GPL test helper, a dev-dependency, does not count."""
    folder = tmp_path / "registry" / "copyleft-1.0.0"
    folder.mkdir(parents=True)
    (folder / "COPYING").write_text("GNU GENERAL PUBLIC LICENSE, Version 3", encoding="utf-8")
    _add_crate(commands.metadata, folder, "copyleft", "1.0.0", "GPL-3.0-or-later", parent="unicase")
    dest = tmp_path / "backend"

    with pytest.raises(bundle_backend.GplFound, match="copyleft") as found:
        bundle_backend.main(["--dest", str(dest), "--engines", str(_engines(tmp_path))])

    assert "gpl-test-helper" not in str(found.value)
    assert not (dest / "THIRD-PARTY-NOTICES.txt").exists()
    assert "no GPL" not in capsys.readouterr().out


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
    report = [("serde", "MIT OR Apache-2.0"), ("copyleft-lib", licence), ("tokio", "MIT")]

    with pytest.raises(bundle_backend.GplFound) as found:
        bundle_backend.check_no_gpl(report)

    message = str(found.value)
    assert "copyleft-lib" in message
    assert "serde" not in message
    assert "tokio" not in message


@pytest.mark.parametrize(
    "licence",
    [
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
        pytest.param("MIT-0", id="mit-0"),
        pytest.param("Apache-2.0", id="apache"),
        pytest.param("BSD-3-Clause", id="bsd"),
        pytest.param("PSF-2.0", id="psf"),
        pytest.param("Apache-2.0 OR BSD-3-Clause", id="spdx-or"),
        pytest.param("MPL-2.0 AND MIT", id="mpl"),
        pytest.param("MIT License", id="free-text"),
        pytest.param(
            "License :: OSI Approved :: MIT License; "
            "License :: OSI Approved :: Apache Software License",
            id="classifiers-joined",
        ),
        pytest.param("", id="none-declared"),
        # what `crates()` says for a crate with a `license-file` and no `license`
        pytest.param("see legal/TERMS.txt", id="license-file"),
        # older crates' slash for a choice (bitflags 1.x)
        pytest.param("MIT/Apache-2.0", id="slash"),
        pytest.param("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT", id="with-exception"),
    ],
)
def test_check_no_gpl_lets_other_licences_pass(licence: str) -> None:
    bundle_backend.check_no_gpl([("serde", "MIT OR Apache-2.0"), ("some-crate", licence)])


def test_gpl_found_names_every_offending_crate() -> None:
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
    """Ruling (v0.2's Task 11 audit): a dual licence with a non-GPL choice passes; the app takes
    that one."""
    bundle_backend.check_no_gpl([("dual-crate", licence)])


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
    with pytest.raises(bundle_backend.GplFound, match="dual-crate"):
        bundle_backend.check_no_gpl([("dual-crate", licence)])


# ---------------------------------------------------------------- the notices


def test_write_notices_carries_the_engines_licences(tmp_path: Path, licences: Path) -> None:
    """llama.cpp, whisper.cpp and ggml are MIT: their notices ship with them, first."""
    dest = tmp_path / "backend"
    dest.mkdir()

    bundle_backend.write_notices(
        dest=dest, crates=[_ring(), _serde()], engines_dir=_engines(tmp_path)
    )

    notices = _notices(dest)
    assert LLAMA_LICENCE in notices
    assert WHISPER_LICENCE in notices
    assert "BINARY: not a licence" not in notices  # licence texts only
    engines_end = max(notices.index(LLAMA_LICENCE), notices.index(WHISPER_LICENCE))
    assert engines_end < notices.index(SQLITE_TITLE) < notices.index("=== ring 0.17.14")


@pytest.mark.parametrize("engine", ["llama", "whisper"])
def test_write_notices_refuses_an_engine_without_its_licence(
    tmp_path: Path, licences: Path, engine: str
) -> None:
    """whisper.cpp's Vulkan build is made in CI, so a step that forgets its LICENSE must stop the
    bundle, not drop the notice without a word."""
    dest = tmp_path / "backend"
    dest.mkdir()
    engines_dir = _engines(tmp_path)
    (engines_dir / engine / "LICENSE").unlink()

    with pytest.raises(Exception, match=engine):
        bundle_backend.write_notices(dest=dest, crates=[_serde()], engines_dir=engines_dir)


def test_write_notices_carries_sqlites_dedication(tmp_path: Path, licences: Path) -> None:
    """libsqlite3-sys builds SQLite into vt-api, and its crate holds no text of SQLite's: the
    dedication is vendored, under its own title, before the crates."""
    dest = tmp_path / "backend"
    dest.mkdir()

    bundle_backend.write_notices(dest=dest, crates=[_ring()], engines_dir=None)

    notices = _notices(dest)
    assert SQLITE_TITLE in notices
    assert notices.index(SQLITE_TITLE) < notices.index(SQLITE) < notices.index("=== ring 0.17.14")


def test_write_notices_has_no_cpython_openssl_or_sqlcipher_section(
    tmp_path: Path, licences: Path
) -> None:
    """v0.2's notices carried CPython's, OpenSSL's and SQLCipher's texts; vt-api links none of
    them. A v0.2 `python/` still in `dest` is not read."""
    dest = tmp_path / "backend"
    stdlib = dest / "python" / "lib" / "python3.14"
    licenses = stdlib / "site-packages" / "sqlcipher3-0.6.4.dist-info" / "licenses"
    licenses.mkdir(parents=True)
    (stdlib / "LICENSE.txt").write_text("PSF LICENSE AGREEMENT FOR PYTHON 3.14", encoding="utf-8")
    (licenses / "LICENSE").write_text("Copyright (c) 2004-2007 Gerhard Haering", encoding="utf-8")

    bundle_backend.write_notices(
        dest=dest, crates=[_ring(), _serde()], engines_dir=_engines(tmp_path)
    )

    notices = _notices(dest)
    for header in _headers(notices):
        for name in ("python", "openssl", "sqlcipher", "psf"):
            assert name not in header.lower(), header
    assert "PSF LICENSE AGREEMENT" not in notices
    assert "Gerhard Haering" not in notices


def test_write_notices_puts_each_crate_under_its_name_version_and_licence(
    tmp_path: Path, licences: Path
) -> None:
    dest = tmp_path / "backend"
    dest.mkdir()

    bundle_backend.write_notices(dest=dest, crates=[_ring(), _serde()], engines_dir=None)

    notices = _notices(dest)
    ring = _section(notices, "=== ring 0.17.14 (Apache-2.0 AND ISC) ===")
    assert "TEXT ring LICENSE" in ring
    assert "TEXT ring LICENSE-BoringSSL" in ring
    serde = _section(notices, "=== serde 1.0.228 (MIT OR Apache-2.0) ===")
    assert "TEXT serde LICENSE-MIT" in serde
    assert "TEXT serde LICENSE-APACHE" in serde
    for standard in STANDARD.values():  # a crate with texts of its own needs no standard one
        assert standard not in notices


@pytest.mark.parametrize("vendored", [True, False], ids=["vendored", "not-vendored"])
def test_write_notices_carries_libyamls_notice_when_vendored(
    tmp_path: Path, licences: Path, vendored: bool
) -> None:
    """unsafe-libyaml is libyaml translated to Rust: when its own files lack libyaml's MIT notice
    (Kirill Simonov's and Ingy döt Net's lines), `scripts/licences/libyaml.txt` carries it."""
    if vendored:
        (licences / "libyaml.txt").write_text(f"{LIBYAML}\n", encoding="utf-8")
    dest = tmp_path / "backend"
    dest.mkdir()

    bundle_backend.write_notices(dest=dest, crates=[_ring()], engines_dir=None)

    assert (LIBYAML in _notices(dest)) is vendored


def test_write_notices_without_engines_leaves_them_out(tmp_path: Path, licences: Path) -> None:
    dest = tmp_path / "backend"
    dest.mkdir()

    bundle_backend.write_notices(dest=dest, crates=[_serde()], engines_dir=None)

    notices = _notices(dest)
    assert "llama" not in notices.lower()
    assert "whisper" not in notices.lower()
    assert SQLITE in notices
    assert "=== serde 1.0.228 (MIT OR Apache-2.0) ===" in notices


# ---------------------------------------------------------------- main


def test_main_assembles_from_cargo(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    commands: Commands,
    licences: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """`just bundle-local`: the host's target from rustc, the graph for it, the api built, the
    backend assembled from the target folder, every linked crate's notice written, and the GPL
    check passed (the fixture's GPL test helper is a dev-dependency)."""
    monkeypatch.chdir(tmp_path)  # run from anywhere, cargo still works on the repository
    dest = tmp_path / "src-tauri" / "backend"

    status = bundle_backend.main(["--dest", str(dest), "--engines", str(_engines(tmp_path))])

    assert status == 0
    metadata_argv = ["metadata", "--format-version", "1", "--locked", "--filter-platform", LINUX]
    assert any(run.argv[1:] == metadata_argv for run in commands.runs if run.program == "cargo")
    [build] = commands.builds()
    assert _option(build.argv, "--target") == LINUX
    for run in commands.runs:
        if run.program == "cargo":
            assert run.cwd is not None
            assert run.cwd.resolve() == REPO, run.argv
    assert sorted(p.name for p in dest.iterdir()) == ["THIRD-PARTY-NOTICES.txt", "vt-api"]
    assert (dest / "vt-api").read_bytes() == API
    if not WINDOWS:
        assert os.access(dest / "vt-api", os.X_OK)
    notices = _notices(dest)
    assert LLAMA_LICENCE in notices
    assert WHISPER_LICENCE in notices
    assert SQLITE in notices
    for name, version in LINKED:
        assert f"=== {name} {version} (" in notices, name
    for marker in NEVER_IN_THE_NOTICES:
        assert marker not in notices, marker
    out = capsys.readouterr().out
    assert "no GPL" in out
    assert re.search(rf"\b{len(LINKED)} crates\b", out), out


def test_notices_only_writes_the_notices_for_the_target_without_building(
    tmp_path: Path, commands: Commands, licences: Path
) -> None:
    """The Windows notices, checked from Linux: the graph for the Windows target, no build."""
    dest = tmp_path / "win"

    status = bundle_backend.main(
        [
            "--notices-only", "--target", WINDOWS_TARGET,
            "--dest", str(dest), "--engines", str(_engines(tmp_path)),
        ]
    )  # fmt: skip

    assert status == 0
    assert commands.builds() == []
    metadata_argv = [
        "metadata", "--format-version", "1", "--locked", "--filter-platform", WINDOWS_TARGET,
    ]  # fmt: skip
    assert any(run.argv[1:] == metadata_argv for run in commands.runs if run.program == "cargo")
    assert sorted(p.name for p in dest.iterdir()) == ["THIRD-PARTY-NOTICES.txt"]
    notices = _notices(dest)
    assert LLAMA_LICENCE in notices
    assert "=== windows-link 0.2.1 (MIT OR Apache-2.0) ===" in notices


def test_no_engines_leaves_the_engines_out(
    tmp_path: Path, commands: Commands, licences: Path
) -> None:
    """The Docker image's notices: `--notices-only --no-engines`, with no engines folder at all."""
    dest = tmp_path / "notices"

    status = bundle_backend.main(
        [
            "--notices-only", "--no-engines", "--target", LINUX,
            "--dest", str(dest), "--engines", str(tmp_path / "no-engines-here"),
        ]
    )  # fmt: skip

    assert status == 0
    notices = _notices(dest)
    assert "llama" not in notices.lower()
    assert "whisper" not in notices.lower()
    assert SQLITE in notices
    assert "=== serde 1.0.228 (MIT OR Apache-2.0) ===" in notices


# ---------------------------------------------------------------- the script


def test_the_script_needs_only_the_standard_library() -> None:
    """`just bundle-local` runs it with `uv run --no-project`, CI with the runner's python, and the
    Docker image's build stage with Debian's `python3`. It may use `engines.py`, beside it."""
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


def test_the_script_parses_as_python_3_13() -> None:
    """Debian trixie's `python3` is 3.13: the Docker image's build stage writes the notices with
    it (Task 5)."""
    source = Path(bundle_backend.__file__).read_text(encoding="utf-8")

    ast.parse(source, filename=bundle_backend.__file__, feature_version=(3, 13))


def test_the_script_runs_without_engines_beside_it(tmp_path: Path) -> None:
    """`engines` is imported only where it is needed: the script alone starts, and offers its
    options."""
    alone = tmp_path / "alone" / "bundle_backend.py"
    alone.parent.mkdir()
    shutil.copy(bundle_backend.__file__, alone)

    # the test's own interpreter, ignoring PYTHON* variables and the user's site-packages
    shown = subprocess.run(  # noqa: S603
        [sys.executable, "-E", "-s", str(alone), "--help"],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=False,
    )

    assert shown.returncode == 0, shown.stderr
    for option in ("--dest", "--engines", "--target", "--notices-only", "--no-engines"):
        assert option in shown.stdout, option


def test_the_repository_vendors_the_texts_the_notices_need() -> None:
    """SQLite's dedication (sqlite.org/copyright.html) and the standard texts of the licences a
    crate without licence files declares; v0.2's OpenSSL and SQLCipher texts are gone."""
    licences = Path(bundle_backend.LICENCES)
    assert licences.resolve() == (REPO / "scripts" / "licences").resolve()

    assert "public domain" in (licences / "sqlite.txt").read_text(encoding="utf-8").lower()
    mit = (licences / "spdx" / "MIT.txt").read_text(encoding="utf-8")
    assert "Permission is hereby granted, free of charge" in mit
    apache = (licences / "spdx" / "Apache-2.0.txt").read_text(encoding="utf-8")
    assert "Apache License" in apache
    assert "Version 2.0" in apache
    assert not (licences / "openssl.txt").exists()
    assert not (licences / "sqlcipher.txt").exists()


def test_libyamls_copyright_lines_ship() -> None:
    """unsafe-libyaml (vendored in `packages/unsafe-libyaml`) is libyaml translated to Rust; its
    LICENSE-MIT carries the MIT terms only. libyaml's own notice names Kirill Simonov and Ingy döt
    Net: it ships, from unsafe-libyaml's files or from `scripts/licences/libyaml.txt`."""
    folder = REPO / "packages" / "unsafe-libyaml"
    candidates = [
        file
        for file in folder.iterdir()
        if file.is_file() and file.name.lower().startswith(("licen", "copying", "notice"))
    ]
    candidates.append(REPO / "scripts" / "licences" / "libyaml.txt")

    texts = "\n".join(file.read_text(encoding="utf-8") for file in candidates if file.is_file())

    assert "Kirill Simonov" in texts
    assert "Ingy döt Net" in texts
