"""The Python workspace is pron alone: the Python api (`vt_api`) and its contracts
(`vt_contracts`) are gone, replaced by the Rust api.

Plan: milestone 5, Task 12 ("The Python api is removed").
"""

import importlib.util
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def test_the_python_workspace_is_pron() -> None:
    root = tomllib.loads((REPO / "pyproject.toml").read_text(encoding="utf-8"))

    assert root["tool"]["uv"]["workspace"]["members"] == ["services/pron"]
    assert importlib.util.find_spec("vt_api") is None
    assert importlib.util.find_spec("vt_contracts") is None
