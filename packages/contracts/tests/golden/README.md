# Golden files

The `*.json` files here are recordings of the Python contracts (`vt_contracts`, pydantic), which
the Rust crate `vt-contracts` replaced in milestone 5. The Rust tests in
`packages/contracts/tests/` compare with them: the same JSON forms, and the same values accepted
and refused. Each test's module comment names its golden file.

The recorders (`record_*.py`) ran the Python contracts to write these files. They were deleted
with the Python api, and live in git history at commit `6f457fd`, the last commit that holds the
Python api. Read one back with:

    git show 6f457fd:packages/contracts/tests/golden/record_samples.py

The detached worktree `../voice-tutor-m5-python` is checked out at that commit, if it is still
there. A recorder runs only there: it needs the Python contracts it records.

The golden files are not recorded again. A change to one is a change to the behaviour, and is
made by hand, with its reason.

## Python paths in the tests' comments

The Rust tests' comments name the Python files they were compared with: `vt_contracts`'s
modules, the Python api's (`vt_api/http/ws.py`), `tests/conftest.py`, `tests/golden/record_*.py`
and the like. Those paths are at commit `6f457fd`. A path that starts with `tests/` is relative
to the package that held the test: `packages/contracts/` for the recorders, `services/api/` for
the Python api's own tests (its `tests/conftest.py`):

    git show 6f457fd:packages/contracts/tests/golden/record_validation.py
