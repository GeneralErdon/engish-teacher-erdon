# Golden files

The `*.json` files here are recordings of the Python api, which the Rust api replaced in
milestone 5. The Rust tests in `services/api/tests/` compare their answers with them: the same
input must give what Python gave. Each test's module comment names its golden file.

The recorders (`record_*.py`) ran the Python api to write these files. They were deleted with the
Python api, and live in git history at commit `6f457fd`, the last commit that holds the Python api.
Read one back with:

    git show 6f457fd:services/api/tests/golden/record_sealed.py

The detached worktree `../voice-tutor-m5-python` is checked out at that commit, if it is still
there. A recorder runs only there: it needs the Python api it records.

The golden files are not recorded again. A change to one is a change to the behaviour, and is
made by hand, with its reason.

## Python paths in the tests' comments

The Rust tests' comments name the Python files they were translated from or compared with:
`services/api/src/vt_api/…`, `tests/unit/…`, `tests/integration/…`, `tests/containers/…`,
`tests/golden/record_*.py` and the like. Those paths are at commit `6f457fd`, relative to
`services/api/` when they start with `tests/`:

    git show 6f457fd:services/api/tests/unit/test_lifeline.py
