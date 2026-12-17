"""`scripts/version.py`: the release version, one number in every package (`just bump X.Y.Z`,
`python3 scripts/version.py check`).

Since milestone 5 the api is the Rust workspace at the repository root, whose crates inherit its
`[workspace.package]` version: `/healthz` reports that one. The release versions:
- `apps/desktop/package.json`, the version Tauri gives the installers and the APK, and the one the
  others are checked against;
- the root `Cargo.toml` (`[workspace.package]`), `apps/desktop/src-tauri/Cargo.toml` (`[package]`)
  and `services/pron/pyproject.toml` (`[project]`).
The Python api's `services/api/pyproject.toml` and `packages/contracts/pyproject.toml` are not
versioned any more: they are deleted later in the milestone.

Nothing here touches the repository's own manifests. Each test copies the four it versions into a
temporary folder, at their paths in the repository, and sets them all to `START`; the Python api's
two are small ones written here, at `START` too, so a test fails only on what it is about. The
contract, `apps/desktop/openapi.json`, is copied as well, its `info.version` at `START`: `vt-api`
serves it as committed (`include_str!`), and its contract test holds that `info.version` to the
crate's version, so the release version reaches it too (`just types` no longer regenerates it).
The script is pointed at the copy through its module-level paths (`ROOT`, `APP`, `PACKAGES` and
any other): each path the script names is moved from the repository into the copy. Writing a file
outside the copy fails the test before the file is written.

Plan: milestone 5, Task 10 ("The release version and the development recipes follow the Rust
api").
"""

import json
import re
import shutil
import tomllib
from pathlib import Path
from typing import Any

import pytest
import version

REPO = Path(__file__).resolve().parents[2]

APP = "apps/desktop/package.json"
WORKSPACE = "Cargo.toml"
DESKTOP = "apps/desktop/src-tauri/Cargo.toml"
PRON = "services/pron/pyproject.toml"
# Where each released manifest keeps its own version.
VERSION_KEYS: dict[str, tuple[str, ...]] = {
    APP: ("version",),
    WORKSPACE: ("workspace", "package", "version"),
    DESKTOP: ("package", "version"),
    PRON: ("project", "version"),
}
RELEASED = tuple(VERSION_KEYS)
RUST = (WORKSPACE, DESKTOP)
# The Python api's manifests, and their projects' names.
PYTHON_API = {
    "packages/contracts/pyproject.toml": "vt-contracts",
    "services/api/pyproject.toml": "vt-api",
}
START = "1.2.3"
# The api's contract, and its own version: `info.version`, not a schema property named `version`.
CONTRACT = "apps/desktop/openapi.json"
CONTRACT_VERSION = re.compile(
    r'("info": \{\n\s*"title": "voice-tutor api",\n\s*"version": ")[^"]*"'
)


def parsed(rel: str, text: str) -> Any:
    return json.loads(text) if rel.endswith(".json") else tomllib.loads(text)


def own_table(rel: str, text: str) -> dict[str, Any]:
    """The table that holds the manifest's own version (and its `rust-version`)."""
    table = parsed(rel, text)
    for key in VERSION_KEYS[rel][:-1]:
        table = table[key]
    assert isinstance(table, dict)
    return table


def own_version(root: Path, rel: str) -> str:
    value = own_table(rel, (root / rel).read_text(encoding="utf-8"))[VERSION_KEYS[rel][-1]]
    assert isinstance(value, str)
    return value


def set_version(path: Path, value: str) -> None:
    """Rewrites the copy's own version line, as a maintainer would by hand."""
    if path.suffix == ".json":
        pattern, line = r'^  "version": "[^"]*"', f'  "version": "{value}"'
    else:
        pattern, line = r'^version = "[^"]*"', f'version = "{value}"'
    text, found = re.subn(
        pattern, line, path.read_text(encoding="utf-8"), count=1, flags=re.MULTILINE
    )
    assert found == 1, path
    path.write_text(text, encoding="utf-8", newline="\n")


def put_rust_version_first(path: Path) -> None:
    """Moves `rust-version` to the line before `version`, in the same table."""
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines(keepends=True)
    own = next(i for i, line in enumerate(lines) if line.startswith("version = "))
    rust = next(i for i, line in enumerate(lines) if line.startswith("rust-version = "))
    if rust > own:
        lines.insert(own, lines.pop(rust))
    moved = "".join(lines)
    assert tomllib.loads(moved) == tomllib.loads(text), path
    path.write_text(moved, encoding="utf-8", newline="\n")


@pytest.fixture
def repo(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A copy of the manifests, all at `START`, that the script reads and writes instead."""
    for rel in RELEASED:
        copy = tmp_path / rel
        copy.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(REPO / rel, copy)
        set_version(copy, START)
        assert own_version(tmp_path, rel) == START
    for rel, project in PYTHON_API.items():
        copy = tmp_path / rel
        copy.parent.mkdir(parents=True, exist_ok=True)
        copy.write_text(
            f'[project]\nname = "{project}"\nversion = "{START}"\n', encoding="utf-8", newline="\n"
        )
    contract, found = CONTRACT_VERSION.subn(
        rf'\g<1>{START}"', (REPO / CONTRACT).read_text(encoding="utf-8"), count=1
    )
    assert found == 1, CONTRACT
    (tmp_path / CONTRACT).write_text(contract, encoding="utf-8", newline="\n")
    assert json.loads(contract)["info"]["version"] == START

    def moved(value: object) -> object:
        """A path in the repository, or a tuple of them, at the same place in the copy."""
        if isinstance(value, Path) and value.is_relative_to(REPO):
            return tmp_path / value.relative_to(REPO)
        if isinstance(value, tuple) and value and all(isinstance(path, Path) for path in value):
            return tuple(moved(path) for path in value)
        return value

    for attribute, value in list(vars(version).items()):
        if not attribute.startswith("__") and (copied := moved(value)) is not value:
            monkeypatch.setattr(version, attribute, copied)
    assert tmp_path == version.ROOT

    write_text = Path.write_text

    def write_text_inside_the_copy(
        self: Path,
        data: str,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> int:
        assert self.resolve().is_relative_to(tmp_path.resolve()), f"{self}: outside the copy"
        return write_text(self, data, encoding, errors, newline)

    monkeypatch.setattr(Path, "write_text", write_text_inside_the_copy)
    return tmp_path


def test_check_reads_the_rust_workspace_version(repo: Path) -> None:
    """The root manifest has no `[package]`: its version is `[workspace.package]`'s."""
    assert {rel: version.read(repo / rel) for rel in RELEASED} == dict.fromkeys(RELEASED, START)
    assert version.check() == START


def test_check_names_the_rust_workspace_when_it_is_behind(repo: Path) -> None:
    set_version(repo / WORKSPACE, "1.2.2")

    with pytest.raises(SystemExit) as caught:
        version.check()

    message = caught.value.code
    assert isinstance(message, str)
    assert START in message
    # Named from the repository's root, so not mistaken for `apps/desktop/src-tauri/Cargo.toml`.
    assert re.findall(r"([\w./-]+) \((\d+\.\d+\.\d+)\)", message) == [("Cargo.toml", "1.2.2")]


def test_bump_sets_every_package_including_the_rust_workspace(repo: Path) -> None:
    version.bump("7.8.9")

    assert {rel: own_version(repo, rel) for rel in RELEASED} == dict.fromkeys(RELEASED, "7.8.9")
    assert version.check() == "7.8.9"


def test_bump_sets_the_contract_documents_version(repo: Path) -> None:
    """`vt-api` embeds `apps/desktop/openapi.json` as committed, and its contract test
    (`the_document_is_json_for_this_version`) holds `info.version` to the crate's version: a bump
    that leaves it behind fails `cargo test` on the release pull request, and nothing regenerates
    it any more. Only that line changes: the document is served byte for byte and the UI's types
    are generated from it."""
    before = (repo / CONTRACT).read_text(encoding="utf-8")

    version.bump("7.8.9")

    after = (repo / CONTRACT).read_text(encoding="utf-8")
    assert json.loads(after)["info"]["version"] == "7.8.9"
    old, new = before.splitlines(keepends=True), after.splitlines(keepends=True)
    changed = [i for i, (line, then) in enumerate(zip(new, old, strict=True)) if line != then]
    assert [new[i].strip() for i in changed] == ['"version": "7.8.9"']
    assert after.endswith("\n") == before.endswith("\n")


def test_bump_leaves_rust_version_alone(repo: Path) -> None:
    """`rust-version` is put on the line before `version`, so that a pattern not anchored at the
    start of the line would replace it first. Only the version line changes."""
    before: dict[str, str] = {}
    for rel in RUST:
        put_rust_version_first(repo / rel)
        before[rel] = (repo / rel).read_text(encoding="utf-8")

    version.bump("7.8.9")

    for rel in RUST:
        after = (repo / rel).read_text(encoding="utf-8")
        assert (
            own_table(rel, after)["rust-version"] == own_table(rel, before[rel])["rust-version"]
        ), rel
        old, new = before[rel].splitlines(keepends=True), after.splitlines(keepends=True)
        own = next(i for i, line in enumerate(old) if line.startswith("version = "))
        changed = [i for i, (line, then) in enumerate(zip(new, old, strict=True)) if line != then]
        assert changed == [own], rel
        assert new[own] == 'version = "7.8.9"\n', rel


def test_the_python_api_packages_are_not_checked(repo: Path) -> None:
    """Behind, they fail neither `check` nor `bump`, which leaves them as they are; gone (as they
    are at the end of the milestone), the script does not miss them."""
    for rel in PYTHON_API:
        set_version(repo / rel, "0.0.1")
    stale = {rel: (repo / rel).read_bytes() for rel in PYTHON_API}

    assert version.check() == START
    version.bump("7.8.9")
    assert {rel: (repo / rel).read_bytes() for rel in PYTHON_API} == stale

    for rel in PYTHON_API:
        (repo / rel).unlink()
    assert version.check() == "7.8.9"
