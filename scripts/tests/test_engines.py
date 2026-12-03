"""`scripts/engines.py`: fetches the engines that `engines.toml` pins (`just engines`).

All offline. Each test builds small archives shaped like the real ones and serves them from a local
HTTP server that records every request:
- llama.cpp: `llama-server` and its libraries (some of them links) in a folder `llama-bNNNNN/` of
  the Linux tarball, or at the top of the Windows zip;
- whisper.cpp: `whisper-server` and its own copy of the ggml libraries, in a folder
  `whisper-bin-ubuntu-x64/` (Linux tarball) or `Release/` (Windows zip);
- python-build-standalone: a folder `python/`, in a tarball on both systems.
"""

import ast
import hashlib
import http.client
import http.server
import io
import json
import os
import platform as host
import re
import shutil
import sys
import sysconfig
import tarfile
import tempfile
import threading
import urllib.error
import zipfile
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any, override
from urllib.parse import unquote, urlsplit

import engines
import pytest

REPO = Path(__file__).resolve().parents[2]
PLATFORMS: tuple[engines.Platform, ...] = ("linux-x86_64", "windows-x86_64")
LLAMA_SERVER = b"llama-server, the engine"
WHISPER_SERVER = b"whisper-server, the engine"
PYTHON = b"CPython"
PYTHON_BINARY: dict[engines.Platform, str] = {
    "linux-x86_64": "bin/python3",
    "windows-x86_64": "python.exe",
}
"""Where python-build-standalone keeps the interpreter, inside its `python/` folder."""


# ---------------------------------------------------------------- archives


def _exe(platform: engines.Platform) -> str:
    return ".exe" if platform == "windows-x86_64" else ""


def _lib(platform: engines.Platform, name: str) -> str:
    return f"{name}.dll" if platform == "windows-x86_64" else f"lib{name}.so"


def _tar_gz(files: Mapping[str, bytes], links: Mapping[str, str] | None = None) -> bytes:
    """A gzipped tarball: a folder entry for each folder, files that can run, and `links`
    (name: target) as symbolic links, as in the official archives."""
    folders = sorted(
        {
            str(up)
            for name in files
            for up in PurePosixPath(name).parents
            if up.name not in ("", "..")
        }
    )
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name in folders:
            folder = tarfile.TarInfo(name)
            folder.type = tarfile.DIRTYPE
            folder.mode = 0o755
            archive.addfile(folder)
        for name, content in files.items():
            file = tarfile.TarInfo(name)
            file.size = len(content)
            file.mode = 0o755
            archive.addfile(file, io.BytesIO(content))
        for name, target in (links or {}).items():
            link = tarfile.TarInfo(name)
            link.type = tarfile.SYMTYPE
            link.linkname = target
            archive.addfile(link)
    return buffer.getvalue()


def _zip(files: Mapping[str, bytes]) -> bytes:
    """A zip with no folder entries: only the files."""
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, content in files.items():
            archive.writestr(name, content)
    return buffer.getvalue()


def _engine_archive(
    platform: engines.Platform, files: Mapping[str, bytes], links: Mapping[str, str]
) -> tuple[str, bytes]:
    """The engines come as a zip for Windows and as a tarball for Linux: (suffix, archive)."""
    if platform == "windows-x86_64":
        return ".zip", _zip(files)
    return ".tar.gz", _tar_gz(files, links)


@dataclass
class Mirror:
    """A local HTTP server for the archives. `requests` lists every path asked for, in order.
    A path in `cut` is served half way, then the connection drops."""

    root: Path
    base_url: str
    requests: list[str]
    cut: set[str]

    def publish(self, name: str, content: bytes) -> dict[str, str]:
        """Serves `content` as `name`; returns its manifest entry (`url`, `sha256`)."""
        (self.root / name).write_bytes(content)
        return {"url": f"{self.base_url}/{name}", "sha256": hashlib.sha256(content).hexdigest()}

    def path(self, entry: Mapping[str, str]) -> str:
        """The request path of a manifest entry's URL."""
        return urlsplit(entry["url"]).path


@pytest.fixture
def mirror(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[Mirror]:
    root = tmp_path / "mirror"
    root.mkdir()
    requests: list[str] = []
    cut: set[str] = set()

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            super().__init__(*args, directory=str(root), **kwargs)

        @override
        def do_GET(self) -> None:
            requests.append(self.path)
            if self.path not in cut:
                super().do_GET()
                return
            content = (root / self.path.lstrip("/")).read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            self.wfile.write(content[: len(content) // 2])
            self.close_connection = True

        @override
        def do_HEAD(self) -> None:
            requests.append(self.path)
            super().do_HEAD()

        @override
        def log_message(self, format: str, *args: Any) -> None:
            """Quiet."""

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    # A short poll, so `shutdown` returns at once
    thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    monkeypatch.setenv("no_proxy", "*")  # a developer's proxy never sees the local mirror
    try:
        yield Mirror(root, f"http://127.0.0.1:{server.server_port}", requests, cut)
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def _publish(
    mirror: Mirror,
    platform: engines.Platform,
    name: str,
    files: Mapping[str, bytes],
    links: Mapping[str, str] | None = None,
) -> dict[str, str]:
    """An engine archive for `platform` on the mirror; returns its manifest entry."""
    suffix, archive = _engine_archive(platform, files, links or {})
    return mirror.publish(f"{name}{suffix}", archive)


def _manifest(
    mirror: Mirror,
    platform: engines.Platform,
    *,
    llama_folder: str = "llama-b1/",
    whisper_folder: str = "whisper-bin/",
) -> dict[str, Any]:
    """A manifest shaped like `engines.toml` whose archives for `platform` are on the mirror.

    `*_folder` is where the server binary sits in its archive ("" is the top). The other
    platform's archives and the whisper.cpp source are not on the mirror: fetching them fails.
    """
    exe = _exe(platform)
    llama: dict[str, bytes] = {
        f"{llama_folder}llama-server{exe}": LLAMA_SERVER,
        f"{llama_folder}llama-cli{exe}": b"another llama.cpp tool",
        f"{llama_folder}{_lib(platform, 'ggml-base')}": b"ggml, built with llama.cpp",
        f"{llama_folder}LICENSE": b"MIT",
    }
    whisper: dict[str, bytes] = {
        f"{whisper_folder}whisper-server{exe}": WHISPER_SERVER,
        f"{whisper_folder}whisper-cli{exe}": b"another whisper.cpp tool",
        f"{whisper_folder}{_lib(platform, 'ggml-base')}": b"ggml, built with whisper.cpp",
    }
    llama_links: dict[str, str] = {}
    whisper_links: dict[str, str] = {}
    if platform == "windows-x86_64":
        llama[f"{llama_folder}llama.dll"] = b"libllama"
        whisper[f"{whisper_folder}whisper.dll"] = b"libwhisper"
    else:  # the Linux archives keep each library once, behind a chain of links
        llama[f"{llama_folder}libllama.so.1.1.0"] = b"libllama"
        llama_links[f"{llama_folder}libllama.so.1"] = "libllama.so.1.1.0"
        llama_links[f"{llama_folder}libllama.so"] = "libllama.so.1"
        whisper[f"{whisper_folder}libwhisper.so.1.9.5"] = b"libwhisper"
        whisper_links[f"{whisper_folder}libwhisper.so.1"] = "libwhisper.so.1.9.5"
    python = {f"python/{PYTHON_BINARY[platform]}": PYTHON, "python/Lib/os.py": b"# os"}

    llama_entry = _publish(mirror, platform, f"llama-{platform}", llama, llama_links)
    whisper_entry = _publish(mirror, platform, f"whisper-{platform}", whisper, whisper_links)
    python_entry = mirror.publish(f"cpython-{platform}.tar.gz", _tar_gz(python))

    (other,) = (p for p in PLATFORMS if p != platform)
    elsewhere = {"url": f"{mirror.base_url}/{other}.zip", "sha256": "0" * 64}
    source = {"url": f"{mirror.base_url}/whisper-source.tar.gz", "sha256": "1" * 64}
    return {
        "llama": {"version": "b1", platform: llama_entry, other: elsewhere},
        "whisper": {"version": "v1", "source": source, platform: whisper_entry, other: elsewhere},
        "python": {"version": "3.14.0", platform: python_entry, other: elsewhere},
    }


def _toml(manifest: Mapping[str, Mapping[str, Any]]) -> str:
    lines: list[str] = []
    for engine, table in manifest.items():
        lines += [f"[{engine}]", f"version = {json.dumps(table['version'])}"]
        for key, value in table.items():
            if key != "version":
                lines += [
                    f"[{engine}.{key}]",
                    *(f"{k} = {json.dumps(v)}" for k, v in value.items()),
                ]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- verify


def test_verify_rejects_a_wrong_digest(tmp_path: Path) -> None:
    file = tmp_path / "llama-b1-bin-ubuntu-vulkan-x64.tar.gz"
    file.write_bytes(b"not the archive that engines.toml pins")
    actual = hashlib.sha256(file.read_bytes()).hexdigest()
    expected = hashlib.sha256(b"the archive that engines.toml pins").hexdigest()

    with pytest.raises(engines.ChecksumMismatch) as mismatch:
        engines.verify(file, expected)

    message = str(mismatch.value)
    assert file.name in message
    assert expected in message
    assert actual in message


def test_verify_accepts_the_right_digest(tmp_path: Path) -> None:
    file = tmp_path / "whisper-bin-x64.zip"
    file.write_bytes(b"the archive that engines.toml pins")

    engines.verify(file, hashlib.sha256(b"the archive that engines.toml pins").hexdigest())


# ---------------------------------------------------------------- fetch


@pytest.mark.parametrize(
    ("platform", "llama_folder", "whisper_folder"),
    [
        pytest.param("linux-x86_64", "llama-b1/", "whisper-bin-ubuntu-x64/", id="linux-in-folders"),
        pytest.param("linux-x86_64", "", "", id="linux-flat"),
        pytest.param("windows-x86_64", "", "Release/", id="windows-flat-and-release"),
        pytest.param("windows-x86_64", "llama-b1-bin-win/", "", id="windows-in-folder-and-flat"),
    ],
)
def test_fetch_lays_out_each_engine_in_its_own_folder(
    mirror: Mirror,
    tmp_path: Path,
    platform: engines.Platform,
    llama_folder: str,
    whisper_folder: str,
) -> None:
    manifest = _manifest(mirror, platform, llama_folder=llama_folder, whisper_folder=whisper_folder)
    dest = tmp_path / "engines"

    engines.fetch(manifest, dest, platform)

    exe = _exe(platform)
    assert (dest / "llama" / f"llama-server{exe}").read_bytes() == LLAMA_SERVER
    assert (dest / "whisper" / f"whisper-server{exe}").read_bytes() == WHISPER_SERVER
    # Each engine has its libraries beside it, and its own ggml: the two copies never mix.
    ggml = _lib(platform, "ggml-base")
    assert (dest / "llama" / ggml).read_bytes() == b"ggml, built with llama.cpp"
    assert (dest / "whisper" / ggml).read_bytes() == b"ggml, built with whisper.cpp"
    assert (dest / "llama" / _lib(platform, "llama")).read_bytes() == b"libllama"
    assert not (dest / "python").exists()  # only on request
    # This platform's two archives, once each: not the other platform's, nor the source.
    assert sorted(mirror.requests) == sorted(
        [mirror.path(manifest["llama"][platform]), mirror.path(manifest["whisper"][platform])]
    )


@pytest.mark.skipif(sys.platform == "win32", reason="links and the exec bit are POSIX")
def test_fetch_keeps_the_library_links_and_the_exec_bit(mirror: Mirror, tmp_path: Path) -> None:
    """`llama-server` loads `libllama.so.1` through its link; a server that lost its exec bit
    could not start."""
    manifest = _manifest(mirror, "linux-x86_64")
    dest = tmp_path / "engines"

    engines.fetch(manifest, dest, "linux-x86_64")

    assert (dest / "llama" / "libllama.so.1").read_bytes() == b"libllama"
    assert (dest / "whisper" / "libwhisper.so.1").read_bytes() == b"libwhisper"
    assert os.access(dest / "llama" / "llama-server", os.X_OK)
    assert os.access(dest / "whisper" / "whisper-server", os.X_OK)


@pytest.mark.parametrize("platform", PLATFORMS)
def test_fetch_lays_out_python_only_when_asked(
    mirror: Mirror, tmp_path: Path, platform: engines.Platform
) -> None:
    manifest = _manifest(mirror, platform)
    dest = tmp_path / "engines"

    engines.fetch(manifest, dest, platform, only=("python",))

    # The whole of `python/`, not only the folder that holds the interpreter.
    assert (dest / "python" / PYTHON_BINARY[platform]).read_bytes() == PYTHON
    assert (dest / "python" / "Lib" / "os.py").read_bytes() == b"# os"
    assert not (dest / "llama").exists()
    assert not (dest / "whisper").exists()
    assert mirror.requests == [mirror.path(manifest["python"][platform])]


def test_fetch_uses_the_cache(mirror: Mirror, tmp_path: Path) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    dest = tmp_path / "engines"
    engines.fetch(manifest, dest, "linux-x86_64")
    downloaded = list(mirror.requests)

    engines.fetch(manifest, dest, "linux-x86_64")  # everything is in place
    shutil.rmtree(dest / "llama")
    shutil.rmtree(dest / "whisper")
    engines.fetch(manifest, dest, "linux-x86_64")  # laid out again, from dest/.cache

    assert len(downloaded) == 2
    assert mirror.requests == downloaded  # no request after the first fetch
    assert (dest / ".cache").is_dir()
    assert (dest / "llama" / "llama-server").read_bytes() == LLAMA_SERVER
    assert (dest / "whisper" / "whisper-server").read_bytes() == WHISPER_SERVER


def test_a_download_with_the_wrong_digest_lays_out_nothing(mirror: Mirror, tmp_path: Path) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    manifest["llama"]["linux-x86_64"]["sha256"] = hashlib.sha256(b"another archive").hexdigest()
    dest = tmp_path / "engines"

    for _ in range(2):  # the second time with whatever the first one left in dest/.cache
        with pytest.raises(engines.ChecksumMismatch):
            engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

        assert not (dest / "llama").exists()


@pytest.mark.parametrize("platform", PLATFORMS)  # a tarball for Linux, a zip for Windows
def test_extraction_refuses_paths_leading_out(
    mirror: Mirror, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, platform: engines.Platform
) -> None:
    # A temporary folder the script may extract into is under tmp_path too, so the check below
    # sees whatever lands next to it.
    (tmp_path / "tmp").mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path / "tmp"))
    files = {f"llama-server{_exe(platform)}": LLAMA_SERVER, "../evil": b"outside"}
    suffix, archive = _engine_archive(platform, files, {})
    manifest = _manifest(mirror, platform)
    manifest["llama"][platform] = mirror.publish(f"evil-llama{suffix}", archive)
    dest = tmp_path / "work" / "engines"

    with pytest.raises(Exception, match="evil"):
        engines.fetch(manifest, dest, platform, only=("llama",))

    assert list(tmp_path.rglob("evil")) == []
    assert not (dest / "llama").exists()


# ---------------------------------------------------------------- platform


def _pretend(
    monkeypatch: pytest.MonkeyPatch, system: str, machine: str, sys_platform: str, sysconfig_os: str
) -> None:
    """Every way the standard library tells the OS and the CPU says the same thing."""
    uname = host.uname_result(system, "test", "1", "1", machine)
    monkeypatch.setattr(host, "system", lambda: system)
    monkeypatch.setattr(host, "machine", lambda: machine)
    monkeypatch.setattr(host, "uname", lambda: uname)
    monkeypatch.setattr(sys, "platform", sys_platform)
    monkeypatch.setattr(sysconfig, "get_platform", lambda: sysconfig_os)


@pytest.mark.parametrize(
    ("system", "machine", "sys_platform", "sysconfig_os", "expected"),
    [
        pytest.param("Linux", "x86_64", "linux", "linux-x86_64", "linux-x86_64", id="linux"),
        pytest.param("Windows", "AMD64", "win32", "win-amd64", "windows-x86_64", id="windows"),
    ],
)
def test_current_platform_names_linux_and_windows_on_x86_64(
    monkeypatch: pytest.MonkeyPatch,
    system: str,
    machine: str,
    sys_platform: str,
    sysconfig_os: str,
    expected: engines.Platform,
) -> None:
    _pretend(monkeypatch, system, machine, sys_platform, sysconfig_os)

    assert engines.current_platform() == expected


@pytest.mark.parametrize(
    ("system", "machine", "sys_platform", "sysconfig_os"),
    [
        pytest.param("Darwin", "arm64", "darwin", "macosx-11.0-arm64", id="macos"),
        pytest.param("Linux", "aarch64", "linux", "linux-aarch64", id="linux-arm64"),
        pytest.param("Windows", "ARM64", "win32", "win-arm64", id="windows-arm64"),
        pytest.param("Windows", "x86", "win32", "win32", id="windows-32-bit"),
    ],
)
def test_unknown_platform_exits(
    monkeypatch: pytest.MonkeyPatch, system: str, machine: str, sys_platform: str, sysconfig_os: str
) -> None:
    _pretend(monkeypatch, system, machine, sys_platform, sysconfig_os)

    with pytest.raises(SystemExit) as exited:
        engines.current_platform()

    assert exited.value.code not in (0, None)  # a failure, with its message or its status


# ---------------------------------------------------------------- the command and the manifest


def test_main_fetches_what_a_manifest_file_pins(mirror: Mirror, tmp_path: Path) -> None:
    manifest = _manifest(mirror, "windows-x86_64")
    path = tmp_path / "engines.toml"
    path.write_text(_toml(manifest), encoding="utf-8")
    dest = tmp_path / "engines"

    assert engines.load_manifest(path) == manifest
    status = engines.main(
        [
            "fetch",
            "--dest",
            str(dest),
            "--platform",
            "windows-x86_64",
            "--only",
            "llama,whisper,python",
            "--manifest",
            str(path),
        ]
    )

    assert status == 0
    assert (dest / "llama" / "llama-server.exe").read_bytes() == LLAMA_SERVER
    assert (dest / "whisper" / "whisper-server.exe").read_bytes() == WHISPER_SERVER
    assert (dest / "python" / "python.exe").read_bytes() == PYTHON


def test_the_repository_manifest_pins_each_engine_for_both_platforms() -> None:
    manifest = engines.load_manifest(REPO / "engines.toml")

    digest = re.compile(r"[0-9a-f]{64}")
    for engine in ("llama", "whisper", "python"):
        assert manifest[engine]["version"], engine
        for platform in PLATFORMS:
            archive = manifest[engine][platform]
            assert archive["url"].startswith("https://"), (engine, platform)
            assert digest.fullmatch(archive["sha256"]), (engine, platform)
    # llama.cpp's official Vulkan builds of the pinned build (spec: "Build, CI and development")
    llama = manifest["llama"]
    build = llama["version"]
    assert llama["linux-x86_64"]["url"].endswith(
        f"/{build}/llama-{build}-bin-ubuntu-vulkan-x64.tar.gz"
    )
    assert llama["windows-x86_64"]["url"].endswith(f"/{build}/llama-{build}-bin-win-vulkan-x64.zip")
    # whisper.cpp's source at the pinned tag, for the Vulkan build in CI (not fetched by `fetch`)
    source = manifest["whisper"]["source"]
    assert source["url"].startswith("https://")
    assert manifest["whisper"]["version"] in source["url"]
    assert digest.fullmatch(source["sha256"])
    # python-build-standalone: CPython 3.14, install_only
    python = manifest["python"]
    assert python["version"].startswith("3.14.")
    for platform in PLATFORMS:
        assert f"cpython-{python['version']}+" in unquote(python[platform]["url"]), platform
        assert "install_only" in python[platform]["url"], platform


# ---------------------------------------------------------------- audit: pins that change


def _server_files(platform: engines.Platform, server: bytes, library: str) -> dict[str, bytes]:
    """A llama.cpp archive in its folder: the server, and one library named after the build."""
    return {
        f"llama-build/llama-server{_exe(platform)}": server,
        f"llama-build/{_lib(platform, library)}": library.encode(),
    }


@pytest.mark.parametrize("platform", PLATFORMS)
def test_a_new_pin_replaces_the_whole_engine_folder(
    mirror: Mirror, tmp_path: Path, platform: engines.Platform
) -> None:
    manifest = _manifest(mirror, platform)
    manifest["llama"][platform] = _publish(
        mirror, platform, "llama-b1", _server_files(platform, b"b1", "only-in-b1")
    )
    dest = tmp_path / "engines"
    engines.fetch(manifest, dest, platform, only=("llama",))

    manifest["llama"][platform] = _publish(
        mirror, platform, "llama-b2", _server_files(platform, b"b2", "only-in-b2")
    )
    engines.fetch(manifest, dest, platform, only=("llama",))

    assert (dest / "llama" / f"llama-server{_exe(platform)}").read_bytes() == b"b2"
    assert (dest / "llama" / _lib(platform, "only-in-b2")).is_file()
    assert not (dest / "llama" / _lib(platform, "only-in-b1")).exists()  # nothing stale
    assert len(mirror.requests) == 2


@pytest.mark.parametrize("failure", ["wrong-digest", "leads-out", "no-server"])
def test_a_new_pin_that_fails_leaves_the_engine_in_place(
    mirror: Mirror, tmp_path: Path, failure: str
) -> None:
    """`just engines` fails loudly, and the engine laid out before still runs."""
    manifest = _manifest(mirror, "linux-x86_64")
    dest = tmp_path / "engines"
    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    files = _server_files("linux-x86_64", b"b2", "only-in-b2")
    match failure:
        case "leads-out":
            files["../evil"] = b"outside"
            error = "evil"
        case "no-server":
            del files["llama-build/llama-server"]
            error = "llama-server"
        case _:
            error = hashlib.sha256(b"another archive").hexdigest()  # the expected digest
    entry = _publish(mirror, "linux-x86_64", "llama-b2", files)
    if failure == "wrong-digest":
        entry["sha256"] = error
    manifest["llama"]["linux-x86_64"] = entry

    with pytest.raises(Exception, match=error):
        engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    assert (dest / "llama" / "llama-server").read_bytes() == LLAMA_SERVER
    assert (dest / "llama" / "libllama.so").read_bytes() == b"libllama"


@pytest.mark.parametrize("platform", PLATFORMS)
def test_an_archive_without_the_server_lays_out_nothing(
    mirror: Mirror, tmp_path: Path, platform: engines.Platform
) -> None:
    """A wrong asset pinned (another build, another tool) is refused, and the error names the
    binary it looked for."""
    manifest = _manifest(mirror, platform)
    manifest["llama"][platform] = _publish(
        mirror, platform, "llama-other", {f"llama-build/llama-cli{_exe(platform)}": b"not it"}
    )
    dest = tmp_path / "engines"

    with pytest.raises(Exception, match="llama-server"):
        engines.fetch(manifest, dest, platform, only=("llama",))

    assert [p.name for p in dest.iterdir() if p.name != ".cache"] == []


@pytest.mark.skipif(sys.platform == "win32", reason="links need a privilege on Windows")
def test_a_link_in_place_of_an_engine_folder_is_replaced_not_followed(
    mirror: Mirror, tmp_path: Path
) -> None:
    """A developer who pointed `.engines/llama` at a build of their own gets the pin back, and
    their build is left as it was."""
    own_build = tmp_path / "my-llama-build"
    own_build.mkdir()
    (own_build / "llama-server").write_bytes(b"my own build")
    dest = tmp_path / "engines"
    dest.mkdir()
    (dest / "llama").symlink_to(own_build, target_is_directory=True)
    manifest = _manifest(mirror, "linux-x86_64")

    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    assert not (dest / "llama").is_symlink()
    assert (dest / "llama" / "llama-server").read_bytes() == LLAMA_SERVER
    assert (own_build / "llama-server").read_bytes() == b"my own build"


def test_a_laid_out_pin_is_not_extracted_again_but_a_lost_binary_is(
    mirror: Mirror, tmp_path: Path
) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    dest = tmp_path / "engines"
    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))
    (dest / "llama" / "LICENSE").write_bytes(b"left as it is")

    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))
    assert (dest / "llama" / "LICENSE").read_bytes() == b"left as it is"

    (dest / "llama" / "llama-server").unlink()  # an antivirus took it
    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))
    assert (dest / "llama" / "llama-server").read_bytes() == LLAMA_SERVER
    assert len(mirror.requests) == 1  # every lay-out after the first came from the cache


@pytest.mark.parametrize(("first", "second"), [PLATFORMS, PLATFORMS[::-1]])
def test_the_other_platform_replaces_the_layout(
    mirror: Mirror, tmp_path: Path, first: engines.Platform, second: engines.Platform
) -> None:
    """CI may fetch Windows engines on a Linux runner into a folder used before."""
    dest = tmp_path / "engines"
    engines.fetch(_manifest(mirror, first), dest, first, only=("llama",))

    engines.fetch(_manifest(mirror, second), dest, second, only=("llama",))

    assert (dest / "llama" / f"llama-server{_exe(second)}").read_bytes() == LLAMA_SERVER
    assert not (dest / "llama" / f"llama-server{_exe(first)}").exists()


# ---------------------------------------------------------------- audit: downloads and cache


@pytest.mark.parametrize("failure", ["wrong-digest", "connection-drops", "not-found"])
def test_a_failed_download_leaves_no_file_behind(
    mirror: Mirror, tmp_path: Path, failure: str
) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    entry = manifest["llama"]["linux-x86_64"]
    if failure == "wrong-digest":
        entry["sha256"] = hashlib.sha256(b"another archive").hexdigest()
    if failure == "connection-drops":
        mirror.cut.add(mirror.path(entry))
    if failure == "not-found":
        entry["url"] = entry["url"].replace("/llama-", "/missing-llama-")
    dest = tmp_path / "engines"

    with pytest.raises((engines.ChecksumMismatch, OSError, http.client.HTTPException)) as failed:
        engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    if isinstance(failed.value, urllib.error.HTTPError):
        failed.value.close()  # the 404 response it carries: unclosed, it warns when collected
    assert [p for p in dest.rglob("*") if not p.is_dir()] == []


def test_a_corrupted_cached_archive_is_downloaded_again(mirror: Mirror, tmp_path: Path) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    entry = manifest["llama"]["linux-x86_64"]
    archive = (mirror.root / Path(mirror.path(entry)).name).read_bytes()
    dest = tmp_path / "engines"
    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))
    [cached] = [p for p in dest.rglob("*") if p.is_file() and p.read_bytes() == archive]
    cached.write_bytes(b"a disk error")
    shutil.rmtree(dest / "llama")

    engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    assert mirror.requests == [mirror.path(entry)] * 2
    assert (dest / "llama" / "llama-server").read_bytes() == LLAMA_SERVER


# ---------------------------------------------------------------- audit: archives leading out


@pytest.mark.parametrize(
    ("kind", "target"),
    [
        pytest.param(tarfile.SYMTYPE, "../../outside", id="relative-link"),
        pytest.param(tarfile.SYMTYPE, "/etc/passwd", id="absolute-link"),
        pytest.param(tarfile.LNKTYPE, "../../outside", id="hard-link"),
    ],
)
def test_extraction_refuses_tar_links_leading_out(
    mirror: Mirror, tmp_path: Path, kind: bytes, target: str
) -> None:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        server = tarfile.TarInfo("llama-server")
        server.size = len(LLAMA_SERVER)
        server.mode = 0o755
        archive.addfile(server, io.BytesIO(LLAMA_SERVER))
        link = tarfile.TarInfo("evil")
        link.type = kind
        link.linkname = target
        archive.addfile(link)
    manifest = _manifest(mirror, "linux-x86_64")
    manifest["llama"]["linux-x86_64"] = mirror.publish("llama-links.tar.gz", buffer.getvalue())
    dest = tmp_path / "work" / "engines"

    with pytest.raises(Exception, match="evil"):
        engines.fetch(manifest, dest, "linux-x86_64", only=("llama",))

    assert list(tmp_path.rglob("evil")) == []
    assert [p.name for p in dest.iterdir() if p.name != ".cache"] == []


@pytest.mark.parametrize(
    "member",
    [
        pytest.param("/evil", id="absolute"),
        pytest.param("C:/evil", id="drive-letter"),
        pytest.param("C:\\evil", id="drive-letter-backslash"),
        pytest.param("C:evil", id="drive-relative"),
        pytest.param("..\\evil", id="backslash-parent"),
        pytest.param("llama-b1/../../evil", id="parent-inside"),
    ],
)
def test_extraction_refuses_zip_members_leading_out(
    mirror: Mirror, tmp_path: Path, member: str
) -> None:
    manifest = _manifest(mirror, "windows-x86_64")
    files = {"llama-b1/llama-server.exe": LLAMA_SERVER, member: b"outside"}
    manifest["llama"]["windows-x86_64"] = _publish(mirror, "windows-x86_64", "llama-zip", files)
    dest = tmp_path / "work" / "engines"

    with pytest.raises(Exception, match="evil"):
        engines.fetch(manifest, dest, "windows-x86_64", only=("llama",))

    assert list(tmp_path.rglob("*evil*")) == []
    assert [p.name for p in dest.iterdir() if p.name != ".cache"] == []


# ---------------------------------------------------------------- audit: the command


def test_fetch_refuses_an_unknown_engine_before_downloading(mirror: Mirror, tmp_path: Path) -> None:
    manifest = _manifest(mirror, "linux-x86_64")
    dest = tmp_path / "engines"

    with pytest.raises(Exception, match="cuda"):
        engines.fetch(manifest, dest, "linux-x86_64", only=("llama", "cuda"))

    assert mirror.requests == []
    assert not (dest / "llama").exists()


@pytest.mark.parametrize(
    "arguments",
    [
        pytest.param(["--only", "llama,cuda"], id="unknown-engine"),
        pytest.param(["--only", ""], id="no-engine"),
        pytest.param(["--platform", "macos-arm64"], id="unknown-platform"),
    ],
)
def test_main_exits_on_what_it_does_not_know(
    mirror: Mirror, tmp_path: Path, arguments: list[str]
) -> None:
    path = tmp_path / "engines.toml"
    path.write_text(_toml(_manifest(mirror, "linux-x86_64")), encoding="utf-8")
    dest = tmp_path / "engines"

    with pytest.raises(SystemExit) as exited:
        engines.main(["fetch", "--dest", str(dest), "--manifest", str(path), *arguments])

    assert exited.value.code not in (0, None)
    assert mirror.requests == []
    assert not (dest / "llama").exists()


def test_main_without_a_platform_fetches_this_computers(
    mirror: Mirror, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "engines.toml"
    path.write_text(_toml(_manifest(mirror, "windows-x86_64")), encoding="utf-8")
    dest = tmp_path / "engines"
    _pretend(monkeypatch, "Windows", "AMD64", "win32", "win-amd64")

    status = engines.main(["fetch", "--dest", str(dest), "--manifest", str(path)])

    assert status == 0
    assert (dest / "llama" / "llama-server.exe").read_bytes() == LLAMA_SERVER
    assert (dest / "whisper" / "whisper-server.exe").read_bytes() == WHISPER_SERVER


def test_the_script_needs_only_the_standard_library() -> None:
    """`just engines` runs it with `uv run --no-project`, and CI with the runner's python."""
    tree = ast.parse((REPO / "scripts" / "engines.py").read_text(encoding="utf-8"))
    imported = {
        alias.name
        for node in ast.walk(tree)
        if isinstance(node, ast.Import)
        for alias in node.names
    }
    imported |= {
        node.module for node in ast.walk(tree) if isinstance(node, ast.ImportFrom) and node.module
    }

    assert {name.split(".")[0] for name in imported} <= sys.stdlib_module_names
