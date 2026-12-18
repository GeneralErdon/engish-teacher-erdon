"""The release version: one number for the whole repository, the same in every package.

`just bump X.Y.Z` sets it in the release pull request; release.yml checks it there and tags the
merge into master as vX.Y.Z. Standard library only, so CI runs it with the runner's python3.

    python3 scripts/version.py check         prints the version; fails if the packages disagree
    python3 scripts/version.py bump 0.2.0    sets it in every package (`just bump` also relocks)
"""

import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Tauri takes the app's version from here (tauri.conf.json points at it): installers and APK.
APP = ROOT / "apps/desktop/package.json"
# The rest follow it, so the api (/healthz), the desktop crate and the images tell the same story.
# The root Cargo.toml's [workspace.package] version is the one vt-api and its crates inherit.
PACKAGES = (
    ROOT / "Cargo.toml",
    ROOT / "apps/desktop/src-tauri/Cargo.toml",
    ROOT / "services/pron/pyproject.toml",
)
# The api's contract, which vt-api serves as it is: its own `info.version` follows too (the api's
# tests hold it to the crate's version).
CONTRACT = ROOT / "apps/desktop/openapi.json"
CONTRACT_VERSION = re.compile(
    r'^(  "info": \{\n(?:    .*\n)*?    "version": )"[^"]*"', re.MULTILINE
)
SEMVER = re.compile(r"\d+\.\d+\.\d+")
# A manifest's first version line is the package's own ([workspace.package], [package],
# [project], the top-level key); anchored, so `rust-version = ` is never it.
TOML_VERSION = re.compile(r'^version = "[^"]*"', re.MULTILINE)
JSON_VERSION = re.compile(r'^  "version": "[^"]*"', re.MULTILINE)


def name(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def read(path: Path) -> str:
    text = path.read_text(encoding="utf-8")
    if path == CONTRACT:
        return str(json.loads(text)["info"]["version"])
    if path.suffix == ".json":
        return str(json.loads(text)["version"])
    manifest = tomllib.loads(text)
    table = (
        manifest.get("workspace", {}).get("package")
        or manifest.get("package")
        or manifest["project"]
    )
    return str(table["version"])


def check() -> str:
    version = read(APP)
    if not SEMVER.fullmatch(version):
        sys.exit(f"{name(APP)}: {version!r} is not X.Y.Z")
    others = (*PACKAGES, CONTRACT)
    if behind := [f"{name(path)} ({read(path)})" for path in others if read(path) != version]:
        sys.exit(f"not at {version}: {', '.join(behind)}. Run `just bump {version}`")
    return version


def bump(version: str) -> None:
    if not SEMVER.fullmatch(version):
        sys.exit(f"{version!r} is not X.Y.Z")
    for path in (APP, *PACKAGES, CONTRACT):
        if path == CONTRACT:
            pattern, line = CONTRACT_VERSION, rf'\g<1>"{version}"'
        elif path.suffix == ".json":
            pattern, line = JSON_VERSION, f'  "version": "{version}"'
        else:
            pattern, line = TOML_VERSION, f'version = "{version}"'
        text, found = pattern.subn(line, path.read_text(encoding="utf-8"), count=1)
        if not found:
            sys.exit(f"{name(path)}: no version line to replace")
        path.write_text(text, encoding="utf-8", newline="\n")


def main(args: list[str]) -> None:
    match args:
        case ["check"]:
            print(check())
        case ["bump", version]:
            bump(version)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
