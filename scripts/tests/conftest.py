"""Makes `scripts/engines.py` importable as `import engines` from these tests.

pytest's importlib mode puts no folder on `sys.path`, so `scripts/` goes there.

pytest also registers the test package `services/api/tests/engines/` as the module `engines`, as
soon as it loads that folder's `conftest.py`: at startup when the folder is on the command line,
or when it collects it. Just before pytest imports the test files here, that package is dropped
from `sys.modules`, so `import engines` finds the script. Collecting the api folder later
registers its package again, and these tests keep the script they imported.
"""

import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]

sys.path.insert(0, str(SCRIPTS))


def pytest_collect_file(file_path: Path) -> None:
    """Called for each file here, before pytest imports any of them."""
    loaded = sys.modules.get("engines")
    if loaded is not None and hasattr(loaded, "__path__"):  # a package: not the script
        del sys.modules["engines"]
